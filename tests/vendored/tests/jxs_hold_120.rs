//! obs#120 (vstack v0.1.25, vstack#38): the strih -> stream JPEG XS link resends what it lost.
//! The receiver (ABI 7) holds each frame up to `hold_ms` for the sender's resends
//! (`cbjxs_set_hold_ms`, only before the first datagram, so right after `cbjxs_open`), and its
//! counters come from `cbjxs_take_hold_stats`. Each jxs source carries the hold as its
//! `jxs_hold_ms` setting (0 = off: no call); a changed hold reopens the receiver. The sender side
//! (`resend_hold_ms` / `resend_cap`) is gated in tests/jxs-output-retry.
//!
//! The gate runs the shipped code against the pinned vstack header: the decisions in
//! `jxs-source-decide.h`, `jxs_apply_hold` with a stub library that records each call, and
//! `jxs_log_status` printing this window's hold counters, all compiled with `-Wformat=2
//! -Wformat-signedness -Werror`.

#[path = "support/vstack.rs"]
mod vstack;

use std::fs;
use std::path::Path;

const SOURCE: &str = "vendor/distroav/src/jxs-source.cpp";
const HEADER: &str = "jxs/recv-ffi/include/camera_box_jxs.h";

fn repo(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("obs#120: read {rel}: {e}"))
}

/// One function of `src` from `signature` to its closing `\n}\n`.
fn function<'a>(src: &'a str, signature: &str) -> &'a str {
    let a = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#120: `{signature}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#120: `{signature}` does not end"));
    &src[a..a + b]
}

#[test]
fn the_pinned_receiver_abi_declares_the_hold() {
    let header = vstack::read(HEADER);
    let abi: u32 = header
        .split("#define CBJXS_ABI_VERSION ")
        .nth(1)
        .and_then(|rest| rest.split('u').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("obs#120: the pinned header has no CBJXS_ABI_VERSION");
    assert!(
        abi >= 7,
        "obs#120: the pinned vstack's receiver ABI is {abi}, below 7"
    );
    for decl in [
        "int cbjxs_set_hold_ms(cbjxs_receiver *rx, uint32_t hold_ms);",
        "int cbjxs_take_hold_stats(cbjxs_receiver *rx, cbjxs_hold_stats *out);",
    ] {
        assert!(
            header.contains(decl),
            "obs#120: the pinned header does not declare `{decl}`"
        );
    }
}

/// The hold is applied right after the open, before anything can read a datagram (the receiver
/// only reads inside `cbjxs_next_frame`), and the open's baseline take restarts the counters.
#[test]
fn the_hold_is_set_right_after_the_open() {
    let src = repo(SOURCE);
    let body = function(&src, "static void jxs_thread(");
    let open = body
        .find("rx = cbjxs_open(")
        .expect("obs#120: no cbjxs_open in jxs_thread");
    let hold = body
        .find("jxs_apply_hold(s, rx, cfg);")
        .expect("obs#120: jxs_thread never applies the hold");
    let next = body
        .find("cbjxs_next_frame(")
        .expect("obs#120: no cbjxs_next_frame in jxs_thread");
    assert!(
        open < hold && hold < next,
        "obs#120: the hold must be set after cbjxs_open and before the first cbjxs_next_frame"
    );
    let baseline = body[hold..next]
        .find("cbjxs_take_hold_stats(rx, &hold_prev);")
        .is_some();
    assert!(
        baseline,
        "obs#120: the open must take the hold's baseline into hold_prev"
    );
}

const HARNESS: &str = r#"
#include <cinttypes>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include "camera_box_jxs.h"
#include "jxs-source-decide.h"

#define LOG_WARNING 200
#define LOG_INFO 300
#define obs_log(level, ...) ((void)(level), printf(__VA_ARGS__), printf("\n"))

struct jxs_source {
	void *source;
};
static const char *obs_source_get_name(void *) { return "PGM"; }
struct stub_state {
	void publish_window(const void *, uint32_t, uint32_t, uint64_t, uint64_t, uint64_t, uint64_t, int64_t) {}
};
static stub_state state_;
static stub_state &cb_jxs_state() { return state_; }

/* the stub library: records each call, answers with `next_ret` */
static int calls = 0;
static uint32_t last_hold = 0;
static int next_ret = 0;
int cbjxs_set_hold_ms(cbjxs_receiver *, uint32_t hold_ms)
{
	calls++;
	last_hold = hold_ms;
	return next_ret;
}
size_t cbjxs_take_error(cbjxs_receiver *, char *buf, size_t len)
{
	return (size_t)snprintf(buf, len, "%s", "the reserve is fixed once the first datagram has come");
}

LIFTED_APPLY

LIFTED_STATUS

int main()
{
	/* the decisions: the setting clamps, a changed hold reopens */
	if (cb_jxs_hold_ms(0) != 0 || cb_jxs_hold_ms(-3) != 0) return 10;
	if (cb_jxs_hold_ms(33) != 33) return 11;
	if (cb_jxs_hold_ms(5000) != 1000) return 12;
	cb_jxs_config a = {7100, 100, 0, 1019, {0}, 0};
	cb_jxs_config b = a;
	if (cb_jxs_reopen_needed(a, b)) return 13;
	b.hold_ms = 33;
	if (!cb_jxs_reopen_needed(a, b)) return 14;

	/* the call: 0 = none; a hold is set and named; a refusal is named, never fatal */
	jxs_source s{nullptr};
	cbjxs_receiver *rx = nullptr;
	jxs_apply_hold(&s, rx, a);
	if (calls != 0) return 20;
	jxs_apply_hold(&s, rx, b);
	if (calls != 1 || last_hold != 33) return 21;
	next_ret = -2;
	jxs_apply_hold(&s, rx, b);
	if (calls != 2) return 22;

	/* the status line: the window's deltas of the hold's counters */
	cbjxs_stats prev{}, now{};
	prev.frames = 1000;
	now.frames = 1150;
	prev.decoder_opens = 1;
	now.decoder_opens = 1;
	prev.fec_repaired = 5;
	now.fec_repaired = 6;
	cbjxs_hold_stats hp{}, h{};
	h.hold_ms = 33;
	h.max_missing_dgrams = 7;
	hp.asked_datagrams = 10;  h.asked_datagrams = 22;
	hp.asked_slices = 1;      h.asked_slices = 3;
	hp.asked_again = 0;       h.asked_again = 2;
	hp.recovered = 9;         h.recovered = 29;
	hp.too_late = 1;          h.too_late = 2;
	hp.requests_sent = 4;     h.requests_sent = 9;
	hp.frames_skipped = 0;    h.frames_skipped = 1;
	jxs_log_status(&s, now, prev, 5.0, 1920, 1080, 0, h, hp);
	return 0;
}
"#;

#[test]
fn the_hold_is_applied_and_its_counters_reach_the_status_line() {
    let src = repo(SOURCE);
    let apply = function(&src, "static void jxs_apply_hold(");
    let status = function(&src, "static void jxs_log_status(");
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("jxs_hold_120_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(
        &harness,
        HARNESS
            .replace("LIFTED_APPLY", &format!("{apply}\n}}\n"))
            .replace("LIFTED_STATUS", &format!("{status}\n}}\n")),
    )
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
        .unwrap_or_else(|e| panic!("obs#120: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#120: the lifted jxs_apply_hold / jxs_log_status do not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#120: the harness did not run");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "obs#120: the harness failed with {:?}:\n{stdout}",
        run.status.code()
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        3,
        "obs#120: two hold lines and one status line expected:\n{stdout}"
    );
    assert!(
        lines[0].contains("hold 33 ms for the sender's resends"),
        "obs#120: the applied hold is named: {}",
        lines[0]
    );
    assert!(
        lines[1].contains(
            "hold 33 ms refused (-2): the reserve is fixed once the first datagram has come"
        ),
        "obs#120: a refused hold is named with the library's reason: {}",
        lines[1]
    );
    assert!(
        lines[2].contains(
            " hold_ms=33 max_missing_dgrams=7 asked_datagrams=12 asked_slices=2 asked_again=2 recovered=20 too_late=1 requests_sent=5 frames_skipped=1 decoder_opens=0 fec_repaired=1 (issue 1387)"
        ),
        "obs#120: the status line carries this window's hold counters, still ending in `decoder_opens=N fec_repaired=N (issue 1387)`:\n{}",
        lines[2]
    );
    let _ = fs::remove_dir_all(&dir);
}
