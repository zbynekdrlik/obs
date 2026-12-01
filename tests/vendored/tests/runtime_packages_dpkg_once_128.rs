//! obs#128: `scripts/genlock-runtime-packages.sh` took 543 s of the strih release job (v0.4.71 tag
//! run 46668942187). `runtime_packages_from_ldd` ran `dpkg -S` once per `ldd` line, and the
//! stage holds hundreds of .so files, each listing the same system libraries. The same path went
//! to dpkg again and again. It must ask dpkg once per unique path, and the result must not change.
//!
//! The test sources the script (its source guard defines only the helpers) with a fake `dpkg` on
//! PATH that logs each call, then feeds it `ldd` output with repeated paths.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

#[test]
fn dpkg_is_asked_once_per_unique_library_path() {
    let dir = std::env::temp_dir().join(format!("obs128-rtp-{}", std::process::id()));
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let log = dir.join("dpkg.log");
    // fake dpkg -S: logs the path, owns /usr/lib/x/libA* (pkg-a) and libB* (pkg-b), nothing else
    let fake = format!(
        "#!/usr/bin/env bash\nset -euo pipefail\n[ \"$1\" = -S ] || exit 2\necho \"$2\" >> '{}'\ncase \"$2\" in\n  */libA*) echo \"pkg-a:amd64: $2\" ;;\n  */libB*) echo \"pkg-b:amd64: $2\" ;;\n  *) exit 1 ;;\nesac\n",
        log.display()
    );
    let dpkg = bin.join("dpkg");
    fs::write(&dpkg, fake).unwrap();
    Command::new("chmod").arg("+x").arg(&dpkg).status().unwrap();

    // 300 .so files' worth of ldd output: the same three system libs each time, one stage lib,
    // and one lib no package owns
    let mut ldd = String::new();
    for _ in 0..300 {
        ldd.push_str("\tlinux-vdso.so.1 (0x00007ffd)\n");
        ldd.push_str("\tlibA.so.1 => /usr/lib/x/libA.so.1 (0x00007f01)\n");
        ldd.push_str("\tlibB.so.2 => /usr/lib/x/libB.so.2 (0x00007f02)\n");
        ldd.push_str("\tlibA2.so.3 => /usr/lib/x/libA2.so.3 (0x00007f03)\n");
        ldd.push_str("\tlibobs.so.30 => /stage/lib/libobs.so.30 (0x00007f04)\n");
        ldd.push_str("\tlibC.so.4 => /opt/odd/libC.so.4 (0x00007f05)\n");
    }
    let input = dir.join("ldd.txt");
    fs::write(&input, ldd).unwrap();

    let script = root().join("scripts/genlock-runtime-packages.sh");
    let out = Command::new("bash")
        .arg("-c")
        .arg(format!(
            "set -euo pipefail; source '{}'; runtime_packages_from_ldd /stage < '{}'",
            script.display(),
            input.display()
        ))
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .output()
        .expect("obs#128: run bash");
    assert!(
        out.status.success(),
        "obs#128: runtime_packages_from_ldd failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "pkg-a\npkg-b\n",
        "obs#128: the package list changed"
    );
    let calls = fs::read_to_string(&log).unwrap_or_default();
    let n = calls.lines().count();
    assert_eq!(
        n, 4,
        "obs#128: dpkg -S ran {n} times for 4 unique system paths (once per ldd line is the 9-minute step)"
    );
    // the unowned lib is noted once, not 300 times
    let notes = String::from_utf8_lossy(&out.stderr)
        .matches("NOTE no apt package owns")
        .count();
    assert_eq!(
        notes, 1,
        "obs#128: the unowned-lib NOTE printed {notes} times"
    );
    let _ = fs::remove_dir_all(&dir);
}
