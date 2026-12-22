//! obs#151: the rig-service contract v2 through the real router, with a recording fake of
//! `systemctl --user` (an external tool) in place of the real one.

mod common;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use obs_rig::{machine, unit, Config, Service};
use serde_json::Value;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

const UNIT: &str = "strih-obs.service";

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new(active: &str) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        common::fake_systemctl(dir.path());
        std::fs::write(dir.path().join("active"), format!("{active}\n")).unwrap();
        std::fs::write(
            dir.path().join("machine.json"),
            r#"{"name":"strih-snv","venue":"snv","addresses":["10.77.9.202","10.77.8.12"]}"#,
        )
        .unwrap();
        Rig { dir }
    }

    fn p(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn cfg(&self) -> Config {
        Config {
            machine: machine::Source::File(self.p("machine.json")),
            state_file: self.p("state/obs-rig.json"),
            unit: unit::Unit {
                systemctl: self.p("systemctl"),
                name: UNIT.into(),
                limit: std::time::Duration::from_secs(20),
            },
            token: None,
            obs_websocket: "127.0.0.1:1".into(),
            config_file: self.p("state/config.json"),
            scenes_seed: self.p("strih-seed.json"),
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.p("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.starts_with("is-active"))
            .map(str::to_string)
            .collect()
    }

    fn touch(&self, name: &str) {
        std::fs::write(self.p(name), "").unwrap();
    }
}

fn app(cfg: Config) -> (axum::Router, Arc<Service>) {
    let svc = Service::new(cfg);
    let peer: SocketAddr = "10.77.9.1:40000".parse().unwrap();
    (
        obs_rig::router(svc.clone()).layer(MockConnectInfo(peer)),
        svc,
    )
}

async fn call(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let code = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (code, serde_json::from_slice(&bytes).unwrap())
}

fn get_status() -> Request<Body> {
    Request::get("/api/status").body(Body::empty()).unwrap()
}

fn put(body: &str) -> Request<Body> {
    Request::put("/api/state")
        .header("content-type", "application/json")
        .header("user-agent", "dcontroller-test")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn read_state(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|_| "<none>".into())
}

#[tokio::test]
async fn status_carries_contract_2_machine_state_and_health() {
    let rig = Rig::new("active");
    let (app, svc) = app(rig.cfg());
    let (code, s) = call(&app, get_status()).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(s["app"], "obs");
    assert_eq!(s["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(s["run_id"], svc.run_id.as_str());
    assert_eq!(s["contract"], 2);
    assert_eq!(s["machine"]["name"], "strih-snv");
    assert_eq!(
        s["machine"]["addresses"],
        serde_json::json!(["10.77.9.202", "10.77.8.12"])
    );
    assert_eq!(s["state"], "on");
    assert_eq!(s["switchable"], true);
    assert_eq!(s["health"], "ok");
    assert_eq!(s["problems"], serde_json::json!([]));
    assert_eq!(s["obs"]["unit"], UNIT);
    assert_eq!(s["obs"]["active"], "active");
}

#[tokio::test]
async fn a_missing_identity_file_is_bad_health_and_no_machine_never_a_guess() {
    let rig = Rig::new("active");
    std::fs::remove_file(rig.p("machine.json")).unwrap();
    let (app, _) = app(rig.cfg());
    let (_, s) = call(&app, get_status()).await;
    assert!(s.get("machine").is_none(), "{s}");
    assert_eq!(s["health"], "bad");
    assert!(s["problems"][0].as_str().unwrap().contains("machine.json"));
}

#[tokio::test]
async fn the_machine_can_come_from_the_services_own_config() {
    let rig = Rig::new("active");
    let mut cfg = rig.cfg();
    cfg.machine = machine::Source::Config {
        name: "stream-pp".into(),
        addresses: vec!["192.168.10.5".into()],
    };
    let (app, _) = app(cfg);
    let (_, s) = call(&app, get_status()).await;
    assert_eq!(s["machine"]["name"], "stream-pp");
    assert_eq!(s["health"], "ok");
}

#[tokio::test]
async fn off_stops_obs_keeps_the_off_and_reads_back_ok() {
    let rig = Rig::new("active");
    let (app, _) = app(rig.cfg());
    let (code, s) = call(&app, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{s}");
    assert_eq!(s["state"], "off");
    assert_eq!(s["health"], "ok");
    assert_eq!(s["obs"]["active"], "inactive");
    assert_eq!(rig.calls(), vec![format!("stop {UNIT}")]);
    assert_eq!(
        read_state(&rig.p("state/obs-rig.json")),
        "{\"state\":\"off\"}\n"
    );

    // A restart of the service (a new instance on the same files) still reports off.
    let (app2, _) = app_again(&rig);
    let (_, s2) = call(&app2, get_status()).await;
    assert_eq!(s2["state"], "off");

    let (code, s) = call(&app, put(r#"{"state":"on"}"#)).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(s["state"], "on");
    assert_eq!(s["health"], "ok");
    assert_eq!(
        rig.calls(),
        vec![format!("stop {UNIT}"), format!("start {UNIT}")]
    );
}

fn app_again(rig: &Rig) -> (axum::Router, Arc<Service>) {
    app(rig.cfg())
}

#[tokio::test]
async fn off_while_obs_still_runs_is_bad_health() {
    let rig = Rig::new("active");
    obs_rig::state::write(&rig.p("state/obs-rig.json"), obs_rig::State::Off).unwrap();
    let (app, _) = app(rig.cfg());
    let (_, s) = call(&app, get_status()).await;
    assert_eq!(s["state"], "off");
    assert_eq!(s["health"], "bad");
    assert!(s["problems"][0]
        .as_str()
        .unwrap()
        .contains("off but its unit is active"));
}

#[tokio::test]
async fn a_bad_body_is_400_and_changes_nothing() {
    let rig = Rig::new("active");
    let (app, _) = app(rig.cfg());
    for body in [r#"{"state":"standby"}"#, "{}", "off"] {
        let (code, s) = call(&app, put(body)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
        assert!(s["error"].is_string(), "{s}");
    }
    assert!(rig.calls().is_empty());
    assert_eq!(read_state(&rig.p("state/obs-rig.json")), "<none>");
}

#[tokio::test]
async fn a_failed_unit_change_is_400_and_puts_the_state_back() {
    let rig = Rig::new("active");
    rig.touch("fail-stop");
    let (app, _) = app(rig.cfg());
    let (code, s) = call(&app, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(
        s["error"]
            .as_str()
            .unwrap()
            .contains("stop strih-obs.service failed"),
        "{s}"
    );
    assert_eq!(
        read_state(&rig.p("state/obs-rig.json")),
        "{\"state\":\"on\"}\n"
    );
    let (_, st) = call(&app, get_status()).await;
    assert_eq!(st["state"], "on");
}

#[tokio::test]
async fn a_second_change_while_one_runs_is_409_and_nothing_queues() {
    let rig = Rig::new("active");
    rig.touch("slow");
    let (app, _) = app(rig.cfg());
    let first = call(&app, put(r#"{"state":"off"}"#));
    let second = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        call(&app, put(r#"{"state":"on"}"#)).await
    };
    let ((c1, s1), (c2, s2)) = tokio::join!(first, second);
    assert_eq!(c1, StatusCode::ACCEPTED, "{s1}");
    assert_eq!(c2, StatusCode::CONFLICT, "{s2}");
    assert!(s2["error"].is_string());
    assert_eq!(rig.calls(), vec![format!("stop {UNIT}")]);
    assert_eq!(s1["state"], "off");
}

#[tokio::test]
async fn a_token_guards_the_write_but_not_the_status() {
    let rig = Rig::new("active");
    let mut cfg = rig.cfg();
    cfg.token = Some("s3cret-token".into());
    let (app, _) = app(cfg);
    let (code, _) = call(&app, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    let wrong = Request::put("/api/state")
        .header("authorization", "Bearer s3cret-tokeX")
        .body(Body::from(r#"{"state":"off"}"#))
        .unwrap();
    assert_eq!(call(&app, wrong).await.0, StatusCode::UNAUTHORIZED);
    assert!(rig.calls().is_empty());
    let right = Request::put("/api/state")
        .header("authorization", "Bearer s3cret-token")
        .body(Body::from(r#"{"state":"off"}"#))
        .unwrap();
    assert_eq!(call(&app, right).await.0, StatusCode::ACCEPTED);
    assert_eq!(call(&app, get_status()).await.0, StatusCode::OK);
}

#[tokio::test]
async fn at_start_an_off_service_stops_a_running_obs_and_an_on_one_leaves_it() {
    let rig = Rig::new("active");
    let svc = Service::new(rig.cfg());
    let did = obs_rig::reconcile(&svc).await;
    assert!(did.text.contains("state on"), "{did:?}");
    assert!(rig.calls().is_empty());

    obs_rig::state::write(&rig.p("state/obs-rig.json"), obs_rig::State::Off).unwrap();
    let did = obs_rig::reconcile(&svc).await;
    assert!(did.text.contains("stopped"), "{did:?}");
    assert_eq!(rig.calls(), vec![format!("stop {UNIT}")]);

    let did = obs_rig::reconcile(&svc).await;
    assert!(did.text.contains("nothing to do"), "{did:?}");
    assert_eq!(rig.calls().len(), 1);
}

#[tokio::test]
async fn a_unit_that_cannot_be_asked_is_bad_health() {
    let rig = Rig::new("active");
    rig.touch("fail-is-active");
    let (app, _) = app(rig.cfg());
    let (_, s) = call(&app, get_status()).await;
    assert_eq!(s["health"], "bad");
    assert!(s["obs"]["active"].is_null());
}

#[test]
fn the_binary_allowed_exit_codes_gate_the_obs_unit() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("obs-rig.json");
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_obs-rig"))
            .args(["allowed", "--state-file"])
            .arg(&state)
            .status()
            .unwrap()
            .code()
    };
    assert_eq!(run(), Some(0), "no state file = on");
    obs_rig::state::write(&state, obs_rig::State::Off).unwrap();
    assert_eq!(run(), Some(1), "off skips the unit");
    obs_rig::state::write(&state, obs_rig::State::On).unwrap();
    assert_eq!(run(), Some(0));
}

#[test]
fn the_binary_reports_its_version() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_obs-rig"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("obs-rig {}", env!("CARGO_PKG_VERSION"))
    );
}

#[tokio::test]
async fn a_failed_start_is_400_and_keeps_the_off() {
    let rig = Rig::new("inactive");
    obs_rig::state::write(&rig.p("state/obs-rig.json"), obs_rig::State::Off).unwrap();
    rig.touch("fail-start");
    let (app, _) = app(rig.cfg());
    let (code, s) = call(&app, put(r#"{"state":"on"}"#)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(
        s["error"]
            .as_str()
            .unwrap()
            .contains("start strih-obs.service failed"),
        "{s}"
    );
    assert_eq!(
        read_state(&rig.p("state/obs-rig.json")),
        "{\"state\":\"off\"}\n"
    );
}

#[tokio::test]
async fn a_hung_systemctl_is_400_and_frees_the_change_lock() {
    let rig = Rig::new("active");
    rig.touch("hang-stop");
    let mut cfg = rig.cfg();
    cfg.unit.limit = std::time::Duration::from_millis(500);
    let (app, _) = app(cfg);
    let t0 = std::time::Instant::now();
    let (code, s) = call(&app, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{s}");
    assert!(s["error"].as_str().unwrap().contains("no answer in"), "{s}");
    assert!(t0.elapsed() < std::time::Duration::from_secs(10));
    // Timed out: systemd's job may still run, so the file keeps what was asked, and the status
    // shows the unit that still runs as bad until it settles or reconcile stops it.
    assert_eq!(
        read_state(&rig.p("state/obs-rig.json")),
        "{\"state\":\"off\"}\n"
    );
    let (_, st) = call(&app, get_status()).await;
    assert_eq!(st["health"], "bad", "{st}");
    std::fs::remove_file(rig.p("hang-stop")).unwrap();
    let (code, _) = call(&app, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::ACCEPTED, "the lock stayed taken");
}

#[tokio::test]
async fn a_timed_out_stop_that_did_stop_obs_keeps_the_off_it_reached() {
    let rig = Rig::new("active");
    rig.touch("late-stop");
    let mut cfg = rig.cfg();
    cfg.unit.limit = std::time::Duration::from_millis(500);
    let (app, _) = app(cfg);
    let (code, s) = call(&app, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{s}");
    assert_eq!(
        read_state(&rig.p("state/obs-rig.json")),
        "{\"state\":\"off\"}\n",
        "the unit stopped, so the file must say off"
    );
    let (_, st) = call(&app, get_status()).await;
    assert_eq!(st["state"], "off");
    assert_eq!(st["health"], "ok");
}

#[tokio::test]
async fn a_timed_out_start_keeps_on_and_shows_bad_until_obs_runs() {
    let rig = Rig::new("inactive");
    obs_rig::state::write(&rig.p("state/obs-rig.json"), obs_rig::State::Off).unwrap();
    rig.touch("hang-start");
    let mut cfg = rig.cfg();
    cfg.unit.limit = std::time::Duration::from_millis(500);
    let (app, _) = app(cfg);
    let (code, s) = call(&app, put(r#"{"state":"on"}"#)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{s}");
    assert_eq!(
        read_state(&rig.p("state/obs-rig.json")),
        "{\"state\":\"on\"}\n"
    );
    let (_, st) = call(&app, get_status()).await;
    assert_eq!(st["health"], "bad", "{st}");
}

#[tokio::test]
async fn reconcile_stops_obs_left_running_after_a_timed_out_stop() {
    let rig = Rig::new("active");
    rig.touch("hang-stop");
    let mut cfg = rig.cfg();
    cfg.unit.limit = std::time::Duration::from_millis(500);
    let svc = Service::new(cfg);
    let router = obs_rig::router(svc.clone()).layer(MockConnectInfo(
        "10.77.9.1:40000".parse::<SocketAddr>().unwrap(),
    ));
    let (code, _) = call(&router, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    std::fs::remove_file(rig.p("hang-stop")).unwrap();
    let did = obs_rig::reconcile(&svc).await;
    assert!(did.text.contains("stopped"), "{did:?}");
    let (_, st) = call(&router, get_status()).await;
    assert_eq!(st["state"], "off");
    assert_eq!(st["health"], "ok");
}

#[tokio::test]
async fn reconcile_skips_a_round_while_a_change_runs_and_never_starts_obs() {
    let rig = Rig::new("active");
    rig.touch("slow");
    let svc = Service::new(rig.cfg());
    let router = obs_rig::router(svc.clone()).layer(MockConnectInfo(
        "10.77.9.1:40000".parse::<SocketAddr>().unwrap(),
    ));
    let change = call(&router, put(r#"{"state":"off"}"#));
    let during = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        obs_rig::reconcile(&svc).await
    };
    let ((code, _), did) = tokio::join!(change, during);
    assert_eq!(code, StatusCode::ACCEPTED);
    assert!(did.text.contains("skipped"), "{did:?}");

    // On with a stopped unit: reconcile leaves it (the operator or Restart= decides).
    obs_rig::state::write(&rig.p("state/obs-rig.json"), obs_rig::State::On).unwrap();
    let did = obs_rig::reconcile(&svc).await;
    assert!(did.text.contains("state on"), "{did:?}");
    assert!(!rig.calls().iter().any(|c| c.starts_with("start")));
}

#[tokio::test]
async fn another_obs_rig_holding_the_state_lock_blocks_changes_and_reconcile() {
    let rig = Rig::new("active");
    obs_rig::state::write(&rig.p("state/obs-rig.json"), obs_rig::State::Off).unwrap();
    let svc = Service::new(rig.cfg());
    let router = obs_rig::router(svc.clone()).layer(MockConnectInfo(
        "10.77.9.1:40000".parse::<SocketAddr>().unwrap(),
    ));
    // Another process's flock: a separate open file description conflicts like one.
    let held = obs_rig::state::try_lock(&rig.p("state/obs-rig.json"))
        .unwrap()
        .expect("free lock");
    assert!(obs_rig::state::try_lock(&rig.p("state/obs-rig.json"))
        .unwrap()
        .is_none());
    let (code, s) = call(&router, put(r#"{"state":"on"}"#)).await;
    assert_eq!(code, StatusCode::CONFLICT, "{s}");
    let did = obs_rig::reconcile(&svc).await;
    assert!(did.text.contains("another obs-rig"), "{did:?}");
    assert!(
        rig.calls().is_empty(),
        "nothing may run while the lock is held"
    );

    drop(held);
    let did = obs_rig::reconcile(&svc).await;
    assert!(did.acted && did.text.contains("stopped"), "{did:?}");
    let (code, _) = call(&router, put(r#"{"state":"on"}"#)).await;
    assert_eq!(code, StatusCode::ACCEPTED);
}

#[test]
fn the_fake_survives_a_quote_in_its_path() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("it's here");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("active"), "active\n").unwrap();
    let out = std::process::Command::new(common::fake_systemctl(&dir))
        .args(["--user", "is-active", "x.service"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "active");
}

/// obs#173: before the fix each test wrote its own fake `systemctl` while other tests' threads
/// spawned processes. A child forked in between held a copy of the fake's writable descriptor
/// until it exec'd, and an exec of the fake in that window failed with "Text file busy"
/// (ETXTBSY): about once in 100 runs of this suite, in a random test (v0.4.97's first tag run).
#[test]
fn the_fake_systemctl_never_hits_a_busy_text_file() {
    let threads: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                for _ in 0..50 {
                    let dir = tempfile::tempdir().unwrap();
                    std::fs::write(dir.path().join("active"), "active\n").unwrap();
                    let out = std::process::Command::new(common::fake_systemctl(dir.path()))
                        .args(["--user", "is-active", "x.service"])
                        .output()
                        .unwrap_or_else(|e| panic!("the fake did not run: {e}"));
                    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "active");
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

#[tokio::test]
async fn a_lock_that_cannot_be_taken_is_500_without_a_path() {
    let rig = Rig::new("active");
    // The lock's place is a directory: opening it for writing fails.
    std::fs::create_dir_all(rig.p("state/obs-rig.json.lock")).unwrap();
    let (app, _) = app(rig.cfg());
    let (code, s) = call(&app, put(r#"{"state":"off"}"#)).await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{s}");
    let e = s["error"].as_str().unwrap();
    assert!(e.contains("state lock"), "{e}");
    assert!(!e.contains('/'), "the answer must not carry a path: {e}");
    assert!(rig.calls().is_empty());
    assert_eq!(read_state(&rig.p("state/obs-rig.json")), "<none>");
}
