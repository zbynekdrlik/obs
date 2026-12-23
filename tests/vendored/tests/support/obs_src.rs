//! The repository root: the OBS sources the parity tests from camera-box read (obs#197). There this
//! helper looks up the pinned obs release; here the sources are this checkout.
//! Use with `#[path = "support/obs_src.rs"] mod obs_src;`.

#![allow(dead_code)] // each test binary uses part of this file

use std::path::{Path, PathBuf};

/// REL in this checkout.
pub fn path(rel: impl AsRef<Path>) -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(rel)
}
