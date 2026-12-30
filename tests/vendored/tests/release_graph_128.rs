//! obs#128: the Linux release's critical path. The strih bundle job no longer waits for the
//! vendored C++ compile gate (~17 min, mostly apt on v0.4.71's tag run 46668942187). The two run in
//! parallel, and the gate still guards the release through `publish-release`'s needs. Windows is
//! not in the Linux publish's needs at all: the Windows workflow attaches its zip later.

use std::fs;
use std::path::PathBuf;

const WF: &str = ".github/workflows/linux-genlock.yml";

fn read(rel: &str) -> String {
    let p = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(rel);
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("obs#128: read {rel}: {e}"))
}

/// The `needs:` list of job `name`: its first `needs:` line before the next top-level job key
/// (a line of exactly two spaces, a name and a colon).
fn needs(wf: &str, name: &str) -> Vec<String> {
    let header = format!("  {name}:");
    let mut lines = wf.lines().skip_while(|l| *l != header);
    assert!(lines.next().is_some(), "obs#128: no job {name}");
    let is_job_key = |l: &str| {
        l.len() > 3 && l.starts_with("  ") && !l.starts_with("   ") && l.trim_end().ends_with(':')
    };
    let line = lines
        .take_while(|l| !is_job_key(l))
        .find(|l| l.trim_start().starts_with("needs:"))
        .unwrap_or_else(|| panic!("obs#128: job {name} has no needs:"));
    line.split('[')
        .nth(1)
        .and_then(|r| r.split(']').next())
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[test]
fn the_strih_build_runs_in_parallel_with_the_compile_gate() {
    let wf = read(WF);
    let strih = needs(&wf, "linux-genlock-build-strih");
    assert!(
        !strih.iter().any(|n| n == "linux-distroav-compile-check"),
        "obs#128: the strih build waits for the compile gate again: {strih:?}"
    );
    assert!(strih.iter().any(|n| n == "dante-input-ffi"), "{strih:?}");
}

#[test]
fn the_release_still_needs_every_linux_gate_and_no_windows_job() {
    let wf = read(WF);
    let publish = needs(&wf, "publish-release");
    for gate in [
        "linux-genlock-build-strih",
        "vendored-tests",
        "linux-distroav-compile-check",
    ] {
        assert!(
            publish.iter().any(|n| n == gate),
            "obs#128: publish-release no longer needs {gate}: {publish:?}"
        );
    }
    assert!(
        !publish.iter().any(|n| n.contains("windows")),
        "obs#128: the Linux release must not wait for Windows: {publish:?}"
    );
}

/// The strih OBS build keeps its ccache between runs (the ubuntu-ci preset builds through ccache,
/// but its cache started empty on every run).
#[test]
fn the_strih_obs_build_keeps_its_compiler_cache() {
    let wf = read(WF);
    let strih = &wf[wf.find("\n  linux-genlock-build-strih:\n").unwrap()..];
    let strih = &strih[..strih.find("\n  publish-release:\n").unwrap()];
    let restore = strih
        .find("name: Restore the OBS compiler cache (obs#128)")
        .expect("obs#128: the strih job does not restore the OBS ccache");
    let build = strih
        .find("      - name: Build OBS\n")
        .expect("obs#128: no Build OBS step");
    assert!(
        restore < build,
        "obs#128: the cache is restored after the build"
    );
    let cache = &strih[restore..build];
    assert!(cache.contains("path: .ccache"), "obs#128: cache path");
    assert!(
        cache.contains("restore-keys:"),
        "obs#128: no restore-keys, a new commit would start cold"
    );
    let step = &strih[build..];
    let step = &step[..step[1..].find("\n      - name:").unwrap_or(step.len())];
    assert!(
        step.contains("CCACHE_DIR: ${{ github.workspace }}/.ccache"),
        "obs#128: Build OBS does not use the cached dir"
    );
    assert!(
        cache.contains("uses: actions/cache/restore@v4"),
        "obs#128: the restore step must not save (only main saves)"
    );
    let save = strih
        .find("name: Save the OBS compiler cache (obs#128, main only)")
        .expect("obs#128: no save step");
    assert!(save > build, "obs#128: the cache is saved before the build");
    let save_step = &strih[save..];
    let save_step = &save_step[..save_step.find("\n      - name:").unwrap_or(save_step.len())];
    assert!(
        save_step.contains("if: github.ref == 'refs/heads/main'")
            && save_step.contains("uses: actions/cache/save@v4"),
        "obs#128: only a run on main may save the ccache (the repo's 10 GB cache cap)"
    );
    let preset = read("vendor/obs-studio/CMakePresets.json");
    let ci = &preset[preset.find("\"name\": \"ubuntu-ci\"").unwrap() + 1..];
    let ci = &ci[..ci.find("\"name\":").unwrap_or(ci.len())];
    assert!(
        ci.contains("\"ENABLE_CCACHE\": true"),
        "obs#128: the ubuntu-ci preset no longer builds through ccache"
    );
}

/// obs#151: every strih bundle carries the rig service (dcontroller's rig-service contract v2), so
/// the strih job needs the obs-rig job and stages its binary as bin/obs-rig.
#[test]
fn the_strih_bundle_carries_the_rig_service() {
    // Comment lines dropped: a commented-out step must not pass.
    let wf: String = read(WF)
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .map(|l| format!("{l}\n"))
        .collect();
    // A change to obs-rig alone must run this workflow (27234fc did not: no crates/** path).
    let paths = &wf[wf.find("    paths:\n").expect("obs#151: no push paths")..];
    let paths = &paths[..paths.find("\npermissions:").unwrap_or(paths.len())];
    assert!(
        paths.contains("      - 'crates/**'\n"),
        "obs#151: an obs-rig-only push would not run CI"
    );
    let strih_needs = needs(&wf, "linux-genlock-build-strih");
    assert!(
        strih_needs.iter().any(|n| n == "obs-rig"),
        "obs#151: the strih build no longer waits for obs-rig: {strih_needs:?}"
    );
    let strih = &wf[wf.find("\n  linux-genlock-build-strih:\n").unwrap()..];
    let strih = &strih[..strih.find("\n  publish-release:\n").unwrap()];
    assert!(
        strih.contains("name: obs-rig-bin"),
        "obs#151: the strih job does not download the obs-rig binary"
    );
    assert!(
        strih.contains("install -D -m 0755 obs-rig-bin/obs-rig stage/bin/obs-rig"),
        "obs#151: the strih stage has no executable bin/obs-rig"
    );
    let job = &wf[wf.find("\n  obs-rig:\n").expect("obs#151: no obs-rig job")..];
    // The job ends at the next top-level job key, whatever its name.
    let end = job[1..]
        .split_inclusive('\n')
        .scan(1usize, |pos, l| {
            let at = *pos;
            *pos += l.len();
            Some((at, l))
        })
        .skip(1)
        .find(|(_, l)| {
            let l = l.trim_end_matches('\n');
            l.len() > 3 && l.starts_with("  ") && !l.starts_with("   ") && l.ends_with(':')
        })
        .map(|(at, _)| at)
        .expect("obs#151: no job after obs-rig");
    let job = &job[..end];
    assert!(
        job.contains("name: obs-rig rig service"),
        "obs#151: wrong job slice"
    );
    for want in [
        "cargo fmt --check",
        "cargo clippy --locked --all-targets -- -D warnings",
        "cargo llvm-cov --locked --fail-under-lines",
        "VERSION matches the obs-rig crate version",
    ] {
        assert!(job.contains(want), "obs#151: the obs-rig job lost '{want}'");
    }
}

/// obs#219: `gh release view` also finds the draft that the Linux run is still filling. An upload
/// in the moment the draft gets published fails with "release not found" (v1.2.3).
#[test]
fn the_windows_publish_waits_for_the_published_release() {
    let wf = read(".github/workflows/windows-genlock.yml");
    let step = wf
        .split("- name: Add the Windows assets to the release")
        .nth(1)
        .expect("obs#219: no step that adds the Windows assets");
    let wait = step
        .lines()
        .map(str::trim)
        .find(|l| l.contains("gh release view") && l.contains("break"))
        .expect("obs#219: no wait for the release");
    assert!(
        wait.contains("--json isDraft") && wait.contains(r#"= "false""#),
        "obs#219: the wait takes a draft for the release: {wait}"
    );
}
