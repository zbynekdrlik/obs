//! obs#186 — a tick's live audio taps run before its audio encoders.
//!
//! libobs calls a mix's audio callbacks from the last connected to the first. dante-input taps the
//! program when it loads, the stream's and the recording's AAC encoders connect later, so they ran
//! first, on the audio thread: on stream-snv (23.12.2026) a pass of 19.3 ms made Dante's push
//! 35 ms after the one before, and its 22.7 ms FIFO ran dry (`tx_underruns`).
//!
//! The harness `tests/c/audio_deferred_outputs_186_harness.c` runs the REAL audio-io.c on a fake
//! clock.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

#[test]
fn a_slow_encoder_never_delays_a_live_tap() {
    let dir = std::env::temp_dir().join(format!("audio-deferred-186-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    let bin = dir.join("harness");
    let audio_io = repo().join("vendor/obs-studio/libobs/media-io/audio-io.c");
    let cc = Command::new("cc")
        .args(["-std=gnu11", "-Wall", "-Wextra", "-Werror"])
        .arg("-Wno-unused-function")
        .arg(format!(
            "-I{}",
            repo().join("vendor/obs-studio/libobs").display()
        ))
        .arg(format!("-DAUDIO_IO_C=\"{}\"", audio_io.display()))
        .arg(repo().join("tests/c/audio_deferred_outputs_186_harness.c"))
        .arg("-o")
        .arg(&bin)
        .args(["-lpthread", "-lm"])
        .output()
        .expect("a C compiler (cc) is required");
    assert!(
        cc.status.success(),
        "obs#186: the harness does not compile:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    let run = Command::new(&bin).output().expect("run the harness");
    let _ = fs::remove_dir_all(&dir);
    assert!(run.status.success(), "harness exit {:?}", run.status.code());
    // N, D (track 1) and V (track 2) first, in upstream's order, whatever the encoders R (12 ms)
    // and S (7 ms) take. R leaves in tick 2: S still runs in that tick, and D runs once.
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "T1 N@0 D@1 V@1 R@1 S@13\n\
         T2 N@0 D@1 V@1 R@1 S@13\n\
         T3 N@0 D@1 V@1 S@1\n"
    );
}

#[test]
fn an_audio_encoder_connects_deferred() {
    let src = fs::read_to_string(repo().join("vendor/obs-studio/libobs/obs-encoder.c"))
        .expect("read obs-encoder.c");
    assert_eq!(
        src.matches("audio_output_connect_deferred(encoder->media, encoder->mixer_idx, &audio_info, receive_audio,")
            .count(),
        1,
        "obs#186: an audio encoder must run after the tick's live taps"
    );
    assert!(!src.contains("audio_output_connect("));
}
