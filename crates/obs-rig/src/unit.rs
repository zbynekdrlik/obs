//! The OBS unit, driven through `systemctl --user` (camera-box's `strih-obs.service`). The path of
//! `systemctl` is a flag, so the tests run a recording fake of that external tool.

use std::path::PathBuf;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct Unit {
    pub systemctl: PathBuf,
    pub name: String,
    /// The longest one systemctl call may take.
    pub limit: std::time::Duration,
}

/// The default bound for one systemctl call.
pub const SYSTEMCTL_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

/// What `systemctl is-active` says, folded to what the status needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// The raw word: active, activating, deactivating, inactive, failed, ...
    pub word: String,
}

impl Activity {
    /// The unit runs or is starting: OBS holds (or is about to hold) devices.
    pub fn running(&self) -> bool {
        matches!(
            self.word.as_str(),
            "active" | "activating" | "reloading" | "refreshing"
        )
    }
}

/// Why a start or stop did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeError {
    /// systemctl gave no answer in time: its job may still run.
    TimedOut(String),
    /// systemctl answered (or could not run): the change did not happen as asked.
    Failed(String),
}

impl std::fmt::Display for ChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChangeError::TimedOut(t) | ChangeError::Failed(t) => f.write_str(t),
        }
    }
}

impl Unit {
    async fn run(&self, verb: &str) -> Result<std::process::Output, ChangeError> {
        let call = Command::new(&self.systemctl)
            .args(["--user", verb, &self.name])
            .kill_on_drop(true)
            .output();
        // A hung systemctl (a stalled user bus) must not hold the change lock for ever: the
        // bound is a guard on an external call, not a tuned wait. OBS's own stop script may take
        // tens of seconds, so it is well above that.
        match tokio::time::timeout(self.limit, call).await {
            Ok(r) => r.map_err(|e| {
                ChangeError::Failed(format!(
                    "{} --user {verb} {}: {e}",
                    self.systemctl.display(),
                    self.name
                ))
            }),
            Err(_) => Err(ChangeError::TimedOut(format!(
                "systemctl --user {verb} {}: no answer in {} ms",
                self.name,
                self.limit.as_millis()
            ))),
        }
    }

    /// The unit's activity. `is-active` exits non-zero for a stopped unit, so only its word counts;
    /// an empty answer (systemctl could not ask) is an error.
    pub async fn activity(&self) -> Result<Activity, String> {
        let out = self.run("is-active").await.map_err(|e| e.to_string())?;
        let word = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if word.is_empty() {
            return Err(format!(
                "systemctl --user is-active {}: no answer ({})",
                self.name,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(Activity { word })
    }

    async fn verb(&self, verb: &str) -> Result<(), ChangeError> {
        let out = self.run(verb).await?;
        if out.status.success() {
            Ok(())
        } else {
            Err(ChangeError::Failed(format!(
                "systemctl --user {verb} {} failed ({}): {}",
                self.name,
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }

    pub async fn start(&self) -> Result<(), ChangeError> {
        self.verb("start").await
    }

    pub async fn stop(&self) -> Result<(), ChangeError> {
        self.verb("stop").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_words() {
        for w in ["active", "activating", "reloading", "refreshing"] {
            assert!(Activity { word: w.into() }.running(), "{w}");
        }
        for w in ["inactive", "failed", "deactivating", "maintenance"] {
            assert!(!Activity { word: w.into() }.running(), "{w}");
        }
    }

    #[tokio::test]
    async fn a_missing_systemctl_is_an_error_naming_it() {
        let u = Unit {
            systemctl: "/nonexistent/systemctl".into(),
            name: "strih-obs.service".into(),
            limit: SYSTEMCTL_LIMIT,
        };
        let e = u.activity().await.unwrap_err();
        assert!(e.contains("/nonexistent/systemctl"), "{e}");
        assert!(u.stop().await.is_err());
    }
}
