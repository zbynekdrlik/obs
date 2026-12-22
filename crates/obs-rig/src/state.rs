//! The service's own on/off (rig-service contract v2, section 3), kept in a file so that off
//! survives a restart and a reboot. No file means on: a fresh box runs OBS as before.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    On,
    Off,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::On => "on",
            State::Off => "off",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    state: State,
}

/// Read the state. A missing file is `On`. An unreadable or corrupt file is an error: the caller
/// decides (the status reports it; `allowed` lets OBS start so a broken file never blacks out a
/// service, and says so on stderr).
pub fn read(path: &Path) -> Result<State, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<StateFile>(&text)
            .map(|f| f.state)
            .map_err(|e| format!("state file {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::On),
        Err(e) => Err(format!("state file {}: {e}", path.display())),
    }
}

/// `<path>.<suffix>`: appended to the whole name, so `a.json` and `a.yaml` never share one.
pub fn beside(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".");
    s.push(suffix);
    s.into()
}

/// Write the state ([`write_file`]).
pub fn write(path: &Path, state: State) -> Result<(), String> {
    let text = serde_json::to_string(&StateFile { state }).expect("state serializes");
    write_file(path, (text + "\n").as_bytes()).map_err(|e| format!("state file {e}"))
}

/// Write a file atomically (a temporary file renamed over the old one), its directory made when it
/// is missing. An error names the path.
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    std::fs::create_dir_all(dir).map_err(|e| err(dir, e))?;
    let tmp = beside(path, "tmp");
    // Synced before and after the rename: a power cut right after `off` must not leave an empty
    // file, which `allowed` would read as "let OBS start".
    let mut f = std::fs::File::create(&tmp).map_err(|e| err(&tmp, e))?;
    std::io::Write::write_all(&mut f, bytes).map_err(|e| err(&tmp, e))?;
    f.sync_all().map_err(|e| err(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| err(path, e))?;
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| err(dir, e))
}

/// The lock that serialises a change and a reconcile across every obs-rig on the same state file:
/// an exclusive `flock` on `<state file>.lock`, held while the returned file lives. `None` when
/// another holder has it (nothing waits).
pub fn try_lock(path: &Path) -> Result<Option<StateLock>, String> {
    let lock = beside(path, "lock");
    if let Some(dir) = lock.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("state dir {}: {e}", dir.display()))?;
        }
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock)
        .map_err(|e| format!("state lock {}: {e}", lock.display()))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(StateLock(f))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("state lock {}: {e}", lock.display())),
    }
}

/// A held state lock. Dropping it unlocks explicitly: a child forked meanwhile (systemctl) shares
/// the open file until its exec closes it, and a plain close would leave the lock with that child
/// for that moment.
pub struct StateLock(std::fs::File);

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The exit code of `obs-rig allowed`, for an `ExecCondition=` on the OBS unit: 0 lets the unit
/// start, 1 skips it cleanly.
pub fn allowed_exit_code(path: &Path) -> (i32, Option<String>) {
    match read(path) {
        Ok(State::On) => (0, None),
        Ok(State::Off) => (1, None),
        Err(e) => (0, Some(format!("{e}; letting OBS start"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_is_on_and_a_written_state_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/state.json");
        assert_eq!(read(&p).unwrap(), State::On);
        write(&p, State::Off).unwrap();
        assert_eq!(read(&p).unwrap(), State::Off);
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "{\"state\":\"off\"}\n"
        );
        write(&p, State::On).unwrap();
        assert_eq!(read(&p).unwrap(), State::On);
        assert!(!beside(&p, "tmp").exists());
    }

    #[test]
    fn a_corrupt_file_is_an_error_and_allowed_lets_obs_start() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state.json");
        std::fs::write(&p, "{\"state\":\"maybe\"}").unwrap();
        assert!(read(&p).is_err());
        let (code, warn) = allowed_exit_code(&p);
        assert_eq!(code, 0);
        assert!(warn.unwrap().contains("letting OBS start"));
    }

    #[test]
    fn allowed_is_0_on_and_1_off() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state.json");
        assert_eq!(allowed_exit_code(&p), (0, None));
        write(&p, State::Off).unwrap();
        assert_eq!(allowed_exit_code(&p), (1, None));
    }

    #[test]
    fn lock_and_temp_names_append_to_the_whole_name() {
        let p = Path::new("/x/obs-rig.json");
        assert_eq!(beside(p, "lock"), Path::new("/x/obs-rig.json.lock"));
        assert_ne!(
            beside(p, "lock"),
            beside(Path::new("/x/obs-rig.yaml"), "lock")
        );
        assert_ne!(
            beside(Path::new("/x/s.lock"), "lock"),
            Path::new("/x/s.lock")
        );
    }

    #[test]
    fn a_state_dir_that_cannot_be_made_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain");
        std::fs::write(&file, "x").unwrap();
        assert!(write(&file.join("state.json"), State::Off).is_err());
    }
}
