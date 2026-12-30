//! `obs-rig`: the forked OBS's rig service (dcontroller's rig-service contract v2, obs#151).
//!
//! OBS has no HTTP API of its own, and a plugin dies with OBS, so it cannot say `off`. This small
//! service runs next to camera-box's OBS unit (`strih-obs.service`) and:
//! - reports the machine (section 2) from `/etc/mediabox/machine.json` or its own flags;
//! - reports and sets OBS's on/off (section 3) by starting and stopping that unit, with the off kept
//!   in a state file that `obs-rig allowed` reads as the unit's `ExecCondition=`;
//! - reports and sets OBS's JPEG XS inputs and program audio offset (section 1, [`config`]).

pub mod config;
pub mod machine;
pub mod obs;
pub mod state;
pub mod unit;

use axum::extract::{ConnectInfo, State as AxState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, MutexGuard};

pub use state::State;

pub const APP: &str = "obs";
pub const CONTRACT: u32 = 2;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct Config {
    pub machine: machine::Source,
    pub state_file: PathBuf,
    pub unit: unit::Unit,
    /// The bearer token a `PUT` must carry, when set. Never logged.
    pub token: Option<String>,
    /// Where OBS's websocket listens.
    pub obs_websocket: String,
    /// Where a config that was set is kept, for `obs-rig seeded`.
    pub config_file: PathBuf,
    /// camera-box's scenes seed: it names the program audio input.
    pub scenes_seed: PathBuf,
}

pub struct Service {
    pub cfg: Config,
    pub run_id: String,
    /// Held for the whole of one change: a second `PUT` meanwhile gets 409, nothing queues.
    change: Mutex<()>,
    /// Held while a config change runs: what a stop waits for.
    config_change: Mutex<()>,
}

impl Service {
    pub fn new(cfg: Config) -> Arc<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Arc::new(Service {
            cfg,
            run_id: format!("{:x}-{:x}", nanos, std::process::id()),
            change: Mutex::new(()),
            config_change: Mutex::new(()),
        })
    }

    /// Wait for the config change in flight, if any; `false` = it still ran at `limit`.
    pub async fn settled(&self, limit: std::time::Duration) -> bool {
        tokio::time::timeout(limit, self.config_change.lock())
            .await
            .is_ok()
    }
}

/// How long a stop waits for a config change in flight. systemd kills a unit 90 s after its SIGTERM.
pub const SETTLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Health from the state asked and the unit's activity (contract section 3: an off service that
/// is fine is `ok`).
pub fn judge(
    state: State,
    activity: &Result<unit::Activity, String>,
) -> (&'static str, Vec<String>) {
    match (state, activity) {
        (_, Err(e)) => ("bad", vec![e.clone()]),
        (State::On, Ok(a)) if a.word == "active" => ("ok", vec![]),
        (State::On, Ok(a)) if a.running() => {
            ("warn", vec![format!("OBS is starting ({})", a.word)])
        }
        (State::On, Ok(a)) => ("bad", vec![format!("OBS is on but its unit is {}", a.word)]),
        (State::Off, Ok(a)) if a.running() => (
            "bad",
            vec![format!("OBS is off but its unit is {}", a.word)],
        ),
        (State::Off, Ok(_)) => ("ok", vec![]),
    }
}

fn worse(a: &'static str, b: &'static str) -> &'static str {
    let rank = |h| match h {
        "bad" => 2,
        "warn" => 1,
        _ => 0,
    };
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

/// The status (contract sections 1-3).
pub async fn status(svc: &Service) -> Value {
    let mut problems = Vec::new();
    let mut health = "ok";
    let (state, state_err) = match state::read(&svc.cfg.state_file) {
        Ok(s) => (s, None),
        Err(e) => (State::On, Some(e)),
    };
    if let Some(e) = state_err {
        health = worse(health, "bad");
        problems.push(format!("{e}; treated as on"));
    }
    let activity = svc.cfg.unit.activity().await;
    let (h, p) = judge(state, &activity);
    health = worse(health, h);
    problems.extend(p);
    if let Err(e) = config::saved(&svc.cfg.config_file) {
        health = worse(health, "warn");
        problems.push(format!("{e}; the seeds hold at the next OBS start"));
    }
    let mut out = json!({
        "app": APP,
        "version": VERSION,
        "run_id": svc.run_id,
        "contract": CONTRACT,
        "state": state.as_str(),
        "switchable": true,
        "obs": {
            "unit": svc.cfg.unit.name,
            "active": activity.as_ref().map(|a| a.word.clone()).ok(),
        },
    });
    match machine::load(&svc.cfg.machine) {
        Ok(m) => out["machine"] = json!(m),
        Err(e) => {
            health = worse(health, "bad");
            problems.push(e);
        }
    }
    out["health"] = json!(health);
    out["problems"] = json!(problems);
    out
}

fn error(code: StatusCode, text: impl Into<String>) -> Response {
    (code, Json(json!({ "error": text.into() }))).into_response()
}

fn authorized(svc: &Service, headers: &HeaderMap) -> bool {
    let Some(want) = svc.cfg.token.as_deref() else {
        return true;
    };
    let got = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    // Compare every byte, so the time does not tell how much of the token matched.
    got.len() == want.len()
        && got
            .bytes()
            .zip(want.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn parse_body(body: &str) -> Result<State, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("body is not JSON: {e}"))?;
    match v.get("state").and_then(Value::as_str) {
        Some("on") => Ok(State::On),
        Some("off") => Ok(State::Off),
        Some(other) => Err(format!("state {other:?} is not \"on\" or \"off\"")),
        None => Err("body has no \"state\"".into()),
    }
}

/// Apply one change: the file first (so a reboot during the change keeps what was asked), then
/// the unit. A failed unit change puts the file back and is refused.
pub async fn apply(svc: &Service, want: State, caller: &str) -> Result<(), String> {
    let before = state::read(&svc.cfg.state_file).unwrap_or(State::On);
    tracing::info!(caller, before = before.as_str(), asked = want.as_str(), unit = %svc.cfg.unit.name, "state change asked");
    if let Err(e) = state::write(&svc.cfg.state_file, want) {
        // The rename may have landed before a later step failed: put the old state back.
        tracing::error!(caller, before = before.as_str(), asked = want.as_str(), error = %e, "state file write failed; nothing applied");
        if let Err(back) = state::write(&svc.cfg.state_file, before) {
            tracing::error!(error = %back, "could not put the state file back");
        }
        return Err(e);
    }
    let done: Result<(), unit::ChangeError> = match want {
        State::On => svc.cfg.unit.start().await,
        State::Off => svc.cfg.unit.stop().await,
    };
    if let Err(e) = done {
        // Failed (systemctl answered no): the change is refused, the old state goes back.
        // Timed out: systemd's job may still run, so the asked state stays; the status shows a
        // mismatch as `bad`, and `reconcile` stops a unit that still runs while the state is off.
        // No second systemctl call here, so a hang never holds the change lock twice.
        let kept = match &e {
            unit::ChangeError::TimedOut(_) => want,
            unit::ChangeError::Failed(_) => before,
        };
        tracing::error!(caller, before = before.as_str(), asked = want.as_str(), kept = kept.as_str(), error = %e, "state change failed");
        if let Err(back) = state::write(&svc.cfg.state_file, kept) {
            // The file may now disagree with the unit; the status compares the two on every
            // read and reports it as `bad`.
            tracing::error!(error = %back, "could not write the kept state");
        }
        return Err(e.to_string());
    }
    let after = svc.cfg.unit.activity().await;
    tracing::info!(
        caller,
        before = before.as_str(),
        asked = want.as_str(),
        unit_after = %after.as_ref().map(|a| a.word.as_str()).unwrap_or("unknown"),
        "state change applied"
    );
    Ok(())
}

async fn get_status(AxState(svc): AxState<Arc<Service>>) -> Json<Value> {
    Json(status(&svc).await)
}

/// Who asked, for the log.
fn caller(peer: SocketAddr, headers: &HeaderMap) -> String {
    let agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-");
    format!("{peer} ({agent})")
}

/// The two locks every change holds until it is done: this process's and the one across
/// processes. Nothing queues: a taken lock is the 409 answer.
fn lock_change<'a>(
    svc: &'a Service,
    caller: &str,
) -> Result<(MutexGuard<'a, ()>, state::StateLock), Response> {
    let Ok(guard) = svc.change.try_lock() else {
        tracing::warn!(caller, "change refused: another change runs");
        return Err(error(StatusCode::CONFLICT, "another change runs"));
    };
    match state::try_lock(&svc.cfg.state_file) {
        Ok(Some(l)) => Ok((guard, l)),
        Ok(None) => {
            tracing::warn!(
                caller,
                "change refused: another obs-rig holds the state lock"
            );
            Err(error(StatusCode::CONFLICT, "another obs-rig runs a change"))
        }
        Err(e) => {
            tracing::error!(caller, error = %e, "change refused: no state lock");
            Err(error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the state lock cannot be taken (see the service log)",
            ))
        }
    }
}

async fn put_state(
    AxState(svc): AxState<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let caller = caller(peer, &headers);
    if !authorized(&svc, &headers) {
        tracing::warn!(caller, "state change refused: no valid bearer token");
        return error(StatusCode::UNAUTHORIZED, "a valid bearer token is required");
    }
    let want = match parse_body(&body) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(caller, error = %e, "state change refused: bad body");
            return error(StatusCode::BAD_REQUEST, e);
        }
    };
    let _locks = match lock_change(&svc, &caller) {
        Ok(l) => l,
        Err(answer) => return answer,
    };
    match apply(&svc, want, &caller).await {
        Ok(()) => (StatusCode::ACCEPTED, Json(status(&svc).await)).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, e),
    }
}

/// What OBS runs on now.
async fn live_config(svc: &Service) -> Result<config::Settings, Response> {
    let read = async {
        config::Live::open(&svc.cfg.obs_websocket, &svc.cfg.scenes_seed)
            .await?
            .read()
            .await
    };
    read.await.map_err(|e| {
        tracing::warn!(error = %e, "config not read");
        error(StatusCode::SERVICE_UNAVAILABLE, e)
    })
}

fn config_answer(c: &config::Settings) -> Response {
    ([(axum::http::header::ETAG, c.etag())], Json(json!(c))).into_response()
}

async fn get_config(AxState(svc): AxState<Arc<Service>>) -> Response {
    live_config(&svc)
        .await
        .map_or_else(|e| e, |c| config_answer(&c))
}

async fn get_schema(AxState(svc): AxState<Arc<Service>>) -> Response {
    live_config(&svc)
        .await
        .map_or_else(|e| e, |c| Json(config::schema(&c)).into_response())
}

async fn put_config(
    AxState(svc): AxState<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let caller = caller(peer, &headers);
    // On its own task: a client that goes away must not leave OBS half changed.
    tokio::spawn(async move { change_config(&svc, &headers, &body, &caller).await })
        .await
        .unwrap_or_else(|e| {
            tracing::error!(error = %e, "config change broke off");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the change broke off (see the service log)",
            )
        })
}

async fn change_config(svc: &Service, headers: &HeaderMap, body: &str, caller: &str) -> Response {
    let refuse = |code: StatusCode, e: String| {
        tracing::warn!(caller, code = code.as_u16(), error = %e, "config change refused");
        error(code, e)
    };
    if !authorized(svc, headers) {
        return refuse(
            StatusCode::UNAUTHORIZED,
            "a valid bearer token is required".into(),
        );
    }
    let want = match config::Settings::from_json(body) {
        Ok(w) => w,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e),
    };
    let if_match = match headers
        .get(axum::http::header::IF_MATCH)
        .map(|v| v.to_str())
    {
        None => None,
        Some(Ok(tag)) => Some(tag),
        Some(Err(_)) => {
            return refuse(StatusCode::BAD_REQUEST, "If-Match is not readable".into());
        }
    };
    let _locks = match lock_change(svc, caller) {
        Ok(l) => l,
        Err(answer) => return answer,
    };
    let _running = svc.config_change.lock().await;
    let cfg = &svc.cfg;
    let done = config::apply(
        &cfg.obs_websocket,
        &cfg.scenes_seed,
        &cfg.config_file,
        &want,
        if_match,
    )
    .await;
    use config::Refusal::*;
    match done {
        Ok((before, now)) => {
            tracing::info!(
                caller,
                before = before.to_json(),
                after = now.to_json(),
                "config change applied"
            );
            config_answer(&now)
        }
        Err(NoObs(e)) => refuse(StatusCode::SERVICE_UNAVAILABLE, e),
        Err(Stale(e)) => refuse(StatusCode::PRECONDITION_FAILED, e),
        Err(Refused(e)) => refuse(StatusCode::BAD_REQUEST, e),
        Err(Failed(e)) => {
            tracing::error!(caller, error = %e, asked = want.to_json(), "config change failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, e)
        }
    }
}

pub fn router(svc: Arc<Service>) -> Router {
    Router::new()
        .route("/api/status", get(get_status))
        .route("/api/state", axum::routing::put(put_state))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/schema", get(get_schema))
        .with_state(svc)
}

/// Off must hold: an off service makes sure OBS does not run. It runs at the start (the boot
/// autostart may have started OBS before the unit's `ExecCondition=` was installed) and then every
/// `RECONCILE_EVERY` (a timed-out stop whose job never ran, or a start by hand). It never starts
/// OBS: `On` leaves the unit to its own `Restart=on-failure` and the operator. It skips a round
/// while a change runs. Returns what it did, for the log.
pub async fn reconcile(svc: &Service) -> Reconciled {
    let Ok(_guard) = svc.change.try_lock() else {
        return Reconciled {
            acted: false,
            text: "a change runs: skipped".into(),
        };
    };
    // Across processes too: an obs-rig exiting on a taken port must not stop an OBS that the
    // live one is switching on.
    let _file_lock = match state::try_lock(&svc.cfg.state_file) {
        Ok(Some(l)) => l,
        Ok(None) => {
            return Reconciled {
                acted: false,
                text: "another obs-rig holds the state lock: skipped".into(),
            }
        }
        Err(e) => {
            return Reconciled {
                acted: false,
                text: format!("no state lock ({e}): skipped"),
            }
        }
    };
    enforce(svc).await
}

/// What one `reconcile` round did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciled {
    /// It tried to stop OBS (stopped, or the stop failed).
    pub acted: bool,
    pub text: String,
}

/// How often `reconcile` runs.
pub const RECONCILE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

async fn enforce(svc: &Service) -> Reconciled {
    let (acted, text) = match state::read(&svc.cfg.state_file) {
        Ok(State::Off) => match svc.cfg.unit.activity().await {
            Ok(a) if a.running() => match svc.cfg.unit.stop().await {
                Ok(()) => (true, format!("state off, unit was {}: stopped", a.word)),
                Err(e) => (
                    true,
                    format!("state off, unit was {}: stop failed: {e}", a.word),
                ),
            },
            Ok(a) => (false, format!("state off, unit {}: nothing to do", a.word)),
            Err(e) => (false, format!("state off, unit unknown: {e}")),
        },
        Ok(State::On) => (false, "state on: unit left as it is".into()),
        Err(e) => (false, format!("{e}: unit left as it is")),
    };
    Reconciled { acted, text }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(w: &str) -> Result<unit::Activity, String> {
        Ok(unit::Activity { word: w.into() })
    }

    #[test]
    fn health_follows_state_and_unit() {
        assert_eq!(judge(State::On, &act("active")).0, "ok");
        assert_eq!(judge(State::On, &act("activating")).0, "warn");
        assert_eq!(judge(State::On, &act("failed")).0, "bad");
        assert_eq!(judge(State::Off, &act("inactive")).0, "ok");
        assert_eq!(judge(State::Off, &act("failed")).0, "ok");
        assert_eq!(judge(State::Off, &act("active")).0, "bad");
        assert_eq!(judge(State::On, &Err("x".into())).0, "bad");
    }

    #[test]
    fn body_parsing() {
        assert_eq!(parse_body(r#"{"state":"off"}"#).unwrap(), State::Off);
        assert_eq!(parse_body(r#"{"state":"on"}"#).unwrap(), State::On);
        assert!(parse_body(r#"{"state":"OFF"}"#).is_err());
        assert!(parse_body(r#"{}"#).is_err());
        assert!(parse_body("off").is_err());
    }

    #[test]
    fn worse_keeps_the_worst() {
        assert_eq!(worse("ok", "warn"), "warn");
        assert_eq!(worse("bad", "warn"), "bad");
        assert_eq!(worse("warn", "ok"), "warn");
    }
}
