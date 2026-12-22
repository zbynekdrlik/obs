//! obs#184 — the dock's 10 s `diag` line names the offset the dock measures now.
//!
//! The log carried the offset only in `LOCKED` / `UPDATED` (a move over 5 ms) and in
//! `LOCK-CORRECT SUGGESTED` (outside the hold band), so a small offset never reached it and a median
//! over the log leaned to the large ones. camera-box compares its release test with the dock on the
//! same run (camera-box#1553) and needs every value.
//!
//! The text of the tokens is checked by running it (a C++ harness against the real header). The
//! glue builds only against the OBS SDK (linux-genlock.yml), so here it is checked as text.

use std::path::PathBuf;
use std::process::Command;

#[allow(dead_code)]
#[path = "support/av_sync_dock_output.rs"]
mod av_sync_dock_output;

const HARNESS_CPP: &str = r#"
#include "camera-box-audio.hpp"
#include <cstdio>

using namespace camerabox;

static void show(const char *name, bool locked, bool stale, const CbAvOffset &est, uint64_t age_ns = 0)
{
	std::printf("%s [%s]\n", name, cb_dock_offset_text(locked, stale, est, age_ns).c_str());
}

int main()
{
	const CbAvOffset late{true, 19.94, 41, 3.21};
	show("LOCKED", true, false, late);
	show("AUDIO_EARLY", true, false, CbAvOffset{true, -893.0, 12, 0.0});
	/* well inside the corrector's hold band: SUGGESTED says nothing, this line does */
	show("SMALL", true, false, CbAvOffset{true, -1.4, 55, 0.6});
	show("UNLOCKED", false, false, late);
	/* the dock shows the last value frozen: not a measurement */
	show("STALE", true, true, late);
	/* locked, but the dock was given no value yet (the program feed just switched) */
	show("NOT_PUBLISHED", true, false, CbAvOffset{});
	/* the marker went silent under a live QR: nothing unlocks the dock and its input reads LIVE */
	show("AGED_IN", true, false, late, CB_DOCK_INPUT_STALE_NS);
	show("AGED_OUT", true, false, late, CB_DOCK_INPUT_STALE_NS + 1);
	return 0;
}
"#;

fn code() -> String {
    av_sync_dock_output::source()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn the_tokens_name_the_published_offset_or_none() {
    let src_dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .join("vendor/av-sync-dock/src");
    let work = std::env::temp_dir().join(format!("av_sync_dock_diag_184_{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("create temp workdir");
    let (src, bin) = (work.join("harness.cpp"), work.join("harness"));
    std::fs::write(&src, HARNESS_CPP).expect("write C++ harness");
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let compile = Command::new(&cxx)
        .args(["-std=c++17", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(&src_dir)
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("failed to invoke C++ compiler '{cxx}': {e}"));
    assert!(
        compile.status.success(),
        "obs#184: camera-box-audio.hpp must define cb_dock_offset_text:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&bin).output().expect("run compiled harness");
    let _ = std::fs::remove_dir_all(&work);
    assert!(run.status.success(), "harness exit {:?}", run.status.code());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "LOCKED [offset_ms=-19.9 matched=41 mad_ms=3.2]\n\
         AUDIO_EARLY [offset_ms=893.0 matched=12 mad_ms=0.0]\n\
         SMALL [offset_ms=1.4 matched=55 mad_ms=0.6]\n\
         UNLOCKED [offset_ms=none matched=0 mad_ms=0.0]\n\
         STALE [offset_ms=none matched=0 mad_ms=0.0]\n\
         NOT_PUBLISHED [offset_ms=none matched=0 mad_ms=0.0]\n\
         AGED_IN [offset_ms=-19.9 matched=41 mad_ms=3.2]\n\
         AGED_OUT [offset_ms=none matched=0 mad_ms=0.0]\n"
    );
}

#[test]
fn the_diag_line_ends_with_the_offset_tokens() {
    let src = code();
    for need in [
        "audio_publish_max_us=%llu\" \" %s\",",
        "camerabox::cb_dock_offset_text(st->cb_lock_state, input_stale, st->cb_published_offset, frames->timestamp - st->cb_published_ns);",
        "(unsigned long long)(st->cb_audio_publish_max_ns.exchange(0) / 1000), dock_offset.c_str());",
    ] {
        assert!(src.contains(need), "obs#184: the diag line lost `{need}`");
    }
}

#[test]
fn the_kept_offset_is_the_one_the_dock_gets() {
    let src = code();
    // Kept where the locked value goes to the dock, and only there.
    assert!(
        src.contains("signal_sync_found(st->context, &si); st->cb_published_offset = est; st->cb_published_ns = frames->timestamp;"),
        "obs#184: the kept offset must be the one signalled to the dock"
    );
    assert_eq!(src.matches("st->cb_published_offset = est;").count(), 1);
    // A new lock source (the program switched feed) drops it, before the switch skips the marker.
    assert!(
        src.contains(
            "st->cb_last_seen_pin_ms = -1; st->cb_published_offset = camerabox::CbAvOffset();"
        ),
        "obs#184: an offset of the previous program feed must not be named for the new one"
    );
}
