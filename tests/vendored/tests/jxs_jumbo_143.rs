//! obs#143 (vstack v0.1.35, vstack#58, camera-box#1543): the JPEG XS receiver C ABI 9 counts the
//! datagrams longer than 1472 (`cbjxs_stats.jumbo_dgrams`: the sender runs 8972-byte jumbo) and the
//! sender's jumbo probes it answered (`probes`). The receiver takes both sizes with no setting.
//! The jxs source's 5 s window line carries both window deltas after `link_mbps=`, so the rig
//! A/B of a jumbo link reads them on the OBS receiver.
//!
//! The gate runs the shipped `jxs_log_status` (`vendor/distroav/src/jxs-source.cpp`), compiled with
//! `-Wformat=2 -Wformat-signedness -Werror` against the pinned vstack header.

#[path = "support/vstack.rs"]
mod vstack;

use std::fs;
use std::path::Path;

const SOURCE: &str = "vendor/distroav/src/jxs-source.cpp";
const HEADER: &str = "jxs/recv-ffi/include/camera_box_jxs.h";

fn repo(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("obs#143: read {rel}: {e}"))
}

/// One function of `src` from `signature` to its closing `\n}\n`.
fn function<'a>(src: &'a str, signature: &str) -> &'a str {
    let a = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#143: `{signature}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#143: `{signature}` does not end"));
    &src[a..a + b]
}

#[test]
fn the_pinned_receiver_abi_counts_jumbo_datagrams_and_probes() {
    let header = vstack::read(HEADER);
    let abi: u32 = header
        .split("#define CBJXS_ABI_VERSION ")
        .nth(1)
        .and_then(|rest| rest.split('u').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("obs#143: the pinned header has no CBJXS_ABI_VERSION");
    assert!(
        abi >= 9,
        "obs#143: the pinned vstack's receiver ABI is {abi}, below 9"
    );
    assert!(
        header.contains("uint64_t jumbo_dgrams;") && header.contains("uint64_t probes;"),
        "obs#143: cbjxs_stats has no jumbo_dgrams / probes at the pinned vstack"
    );
}

const HARNESS: &str = r#"
#include <cinttypes>
#include <cstdint>
#include <cstdio>
#include "camera_box_jxs.h"
#include "jxs-source-decide.h"

struct jxs_source {
	void *source;
};
static const char *obs_source_get_name(void *) { return "Cam 1"; }
#define LOG_INFO 300
#define obs_log(level, ...) ((void)(level), printf(__VA_ARGS__), printf("\n"))
struct stub_state {
	void publish_window(const void *, uint32_t, uint32_t, uint64_t, uint64_t, uint64_t, uint64_t, int64_t) {}
};
static stub_state state_;
static stub_state &cb_jxs_state() { return state_; }

LIFTED

int main()
{
	jxs_source s{nullptr};
	cbjxs_stats prev{}, now{};
	cbjxs_hold_stats hold{}, hold_prev{};
	prev.frames = 1000;
	now.frames = 1250;
	prev.jumbo_dgrams = 100;
	now.jumbo_dgrams = 4100;
	prev.probes = 3;
	now.probes = 4;
	prev.decoder_opens = 4;
	now.decoder_opens = 7;
	jxs_log_status(&s, now, prev, 5.0, 1920, 1080, 0, hold, hold_prev);
	/* a 1472 link: no jumbo datagram, no probe */
	jxs_log_status(&s, prev, prev, 5.0, 1920, 1080, 0, hold, hold_prev);
	return 0;
}
"#;

#[test]
fn the_window_line_carries_this_window_s_jumbo_datagrams_and_probes() {
    let src = repo(SOURCE);
    let f = function(&src, "static void jxs_log_status(");
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("jxs_jumbo_143_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(&harness, HARNESS.replace("LIFTED", &format!("{f}\n}}\n")))
        .expect("write the harness");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let out = std::process::Command::new(&cxx)
        .args([
            "-std=gnu++17",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Wformat-signedness",
            "-Werror",
            "-O1",
        ])
        .arg("-I")
        .arg(vstack::path("jxs/recv-ffi/include"))
        .arg("-I")
        .arg(root.join("vendor/distroav/src"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#143: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#143: the lifted jxs_log_status does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#143: the harness did not run");
    assert!(run.status.success(), "obs#143: the harness failed");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "obs#143: two window lines expected:\n{stdout}"
    );
    assert!(
        lines[0].contains(" link_mbps=0 jumbo_dgrams=4000 probes=1 hold_ms=0 "),
        "obs#143: the window's jumbo deltas sit between link_mbps and hold_ms: {}",
        lines[0]
    );
    assert!(
        lines[1].contains(" jumbo_dgrams=0 probes=0 hold_ms="),
        "obs#143: a 1472 link reads 0 / 0: {}",
        lines[1]
    );
    assert!(
        lines.iter().all(|l| l.ends_with(" (issue 1387)")),
        "obs#143: the line's tail changed:\n{stdout}"
    );
    let _ = fs::remove_dir_all(&dir);
}
