//! obs#163, owner decision 21.12.2026 (camera-box#1637): the priorities of OBS's threads on the
//! strih boxes are frozen at v0.4.90's state. v0.4.91-v0.4.94 raised the JPEG XS inputs, the
//! graphics thread, the Dante device and the program's encoder to nice -5 one after the other; each
//! step only chose which side lost its frames, and the program sender's stalls began with them.
//! A new priority is no fix for a loss: the fix is less work.
//!
//! v0.4.90's one setting stays: `send_nice`, which the vstack library applies to its own `jxs-send`.
//! The render tick's pin (issue 1357) stays too: it covers the sleep before a tick, not the work.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every C, C++ and Rust source under `dir`.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("obs#163: read {dir:?}: {e}")) {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                sources(&path, out);
            }
        } else if path
            .extension()
            .is_some_and(|e| ["c", "h", "cpp", "hpp", "rs"].iter().any(|x| e == *x))
        {
            out.push(path);
        }
    }
}

#[test]
fn no_obs_thread_sets_a_nice() {
    let mut files = Vec::new();
    for dir in [
        "vendor/obs-studio/libobs",
        "vendor/distroav/src",
        "plugins/dante-input",
    ] {
        sources(&root().join(dir), &mut files);
    }
    assert!(
        files.len() > 200,
        "obs#163: only {} sources read",
        files.len()
    );
    let found: Vec<String> = files
        .iter()
        .filter(|f| {
            let text = String::from_utf8_lossy(&fs::read(f).expect("read a source")).into_owned();
            text.contains("setpriority(")
        })
        .map(|f| f.display().to_string())
        .collect();
    assert!(
        found.is_empty(),
        "obs#163: the thread priorities are frozen at v0.4.90's (owner, camera-box#1637), but these set a nice: {found:?}"
    );
}

#[test]
fn the_nice_settings_of_v0_4_91_to_94_are_gone_and_send_nice_stays() {
    let read = |rel: &str| {
        fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#163: read {rel}: {e}"))
    };
    for (file, key) in [
        ("vendor/distroav/src/jxs-source.cpp", "jxs_nice"),
        ("vendor/distroav/src/jxs-output.cpp", "encoder_nice"),
        ("plugins/dante-input/ffi/src/config.rs", "thread_nice"),
        (
            "plugins/dante-input/dante-input.example.toml",
            "thread_nice",
        ),
    ] {
        assert!(!read(file).contains(key), "obs#163: {file} still has {key}");
    }
    let output = read("vendor/distroav/src/jxs-output.cpp");
    assert!(
        output.contains("cfg.send_nice = o->send_nice;")
            && output.contains("obs_data_set_default_int(settings, PROP_SEND_NICE, 0);"),
        "obs#163: send_nice (v0.4.90) must still reach the sender, 0 unless set"
    );
}
