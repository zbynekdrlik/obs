//! Helpers shared by the obs-rig integration tests.

use std::path::{Path, PathBuf};

/// Link `<dir>/systemctl` to the recording fake, which keeps its state in the directory of the
/// path it was run by. Once per dir: a second link fails. A link, never a written wrapper
/// (obs#173): a test that writes an executable while other tests' threads fork can have its exec
/// fail with "Text file busy" (ETXTBSY).
pub fn fake_systemctl(dir: &Path) -> PathBuf {
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-systemctl.sh");
    let link = dir.join("systemctl");
    std::os::unix::fs::symlink(&fake, &link).unwrap();
    link
}
