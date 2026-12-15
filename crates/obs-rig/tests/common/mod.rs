//! Helpers shared by the obs-rig integration tests.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// A path inside a single-quoted shell word: each `'` closes, escapes and reopens the quote.
pub fn sq(s: &str) -> String {
    s.replace('\'', "'\\''")
}

/// Write `<dir>/systemctl`, a wrapper that runs the recording fake with `FAKE_DIR=<dir>`.
pub fn fake_systemctl(dir: &Path) -> PathBuf {
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-systemctl.sh");
    let wrapper = dir.join("systemctl");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/bash\nset -euo pipefail\nFAKE_DIR='{}' exec bash '{}' \"$@\"\n",
            sq(&dir.display().to_string()),
            sq(&fake.display().to_string())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[test]
fn sq_survives_a_quote_in_the_path() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("it's here");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("active"), "active\n").unwrap();
    let out = std::process::Command::new(fake_systemctl(&dir))
        .args(["--user", "is-active", "x.service"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "active");
}
