//! obs#176: `/api/config` and `/api/schema` (rig-service contract, section 1) through the real
//! router, against a fake OBS behind a real websocket.

mod common;
#[path = "common/fake_obs.rs"]
mod fake_obs;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use fake_obs::{FakeObs, Scene};
use http_body_util::BodyExt;
use obs_rig::{machine, unit, Config, Service};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

struct Rig {
    dir: tempfile::TempDir,
    obs: FakeObs,
    svc: Arc<Service>,
    app: axum::Router,
}

struct Answer {
    code: StatusCode,
    etag: Option<String>,
    body: Value,
}

impl Answer {
    fn error(&self) -> &str {
        self.body["error"]
            .as_str()
            .unwrap_or_else(|| panic!("no error in {}", self.body))
    }
}

fn settings(v: Value) -> serde_json::Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// strih-snv as read on 22.12.2026, with two of its cameras.
fn strih() -> Scene {
    let mut s = Scene::default();
    s.jxs.insert(
        "JXS cam2 src".into(),
        settings(
            json!({"jxs_port": 7002, "jxs_camera": 2, "jxs_max_bpp": 0, "jxs_hold_ms": 27,
            "jxs_sender": "10.77.9.62", "genlock_latency_ms_src": 70, "genlock_fifo": true}),
        ),
    );
    // no cap in its settings: the default (0) is what it runs on
    s.jxs.insert(
        "JXS cam3 src".into(),
        settings(json!({"jxs_port": 7003, "jxs_camera": 3, "jxs_hold_ms": 27,
            "jxs_sender": "10.77.9.63", "genlock_latency_ms_src": 70, "genlock_fifo": true})),
    );
    s.audio.insert("ASIO zvuk".into(), 34);
    s
}

fn strih_config() -> Value {
    json!({
        "version": 1,
        "inputs": {
            "JXS cam2 src": {"port": 7002, "camera": 2, "sender": "10.77.9.62", "pin_ms": 70, "max_bpp": 0},
            "JXS cam3 src": {"port": 7003, "camera": 3, "sender": "10.77.9.63", "pin_ms": 70, "max_bpp": 0},
        },
        "program_audio_offset_ms": 34,
    })
}

impl Rig {
    async fn new(scene: Scene) -> Rig {
        Rig::with(scene, |_| {}).await
    }

    async fn with(scene: Scene, change: impl FnOnce(&mut Config)) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        common::fake_systemctl(dir.path());
        std::fs::write(dir.path().join("active"), "active\n").unwrap();
        std::fs::write(
            dir.path().join("strih-seed.json"),
            r#"{"mode":"update-only","program_audio_input":"ASIO zvuk","program_audio_sync_ms":34}"#,
        )
        .unwrap();
        let obs = FakeObs::start(scene).await;
        let mut cfg = Config {
            machine: machine::Source::Config {
                name: "strih-snv".into(),
                addresses: vec!["10.77.9.22".into()],
            },
            state_file: dir.path().join("state/state.json"),
            unit: unit::Unit {
                systemctl: dir.path().join("systemctl"),
                name: "strih-obs.service".into(),
                limit: std::time::Duration::from_secs(20),
            },
            token: None,
            obs_websocket: obs.addr.clone(),
            config_file: dir.path().join("state/config.json"),
            scenes_seed: dir.path().join("strih-seed.json"),
        };
        change(&mut cfg);
        let svc = Service::new(cfg);
        let peer: SocketAddr = "10.77.9.1:40000".parse().unwrap();
        let app = obs_rig::router(svc.clone()).layer(MockConnectInfo(peer));
        Rig { dir, obs, svc, app }
    }

    fn saved(&self) -> PathBuf {
        self.dir.path().join("state/config.json")
    }

    fn saved_json(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.saved()).unwrap()).unwrap()
    }

    async fn send(&self, req: Request<Body>) -> Answer {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let code = res.status();
        let etag = res
            .headers()
            .get("etag")
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("{code}: {}", String::from_utf8_lossy(&bytes)));
        Answer { code, etag, body }
    }

    async fn get(&self, path: &str) -> Answer {
        self.send(Request::get(path).body(Body::empty()).unwrap())
            .await
    }

    async fn put(&self, body: &Value, if_match: Option<&str>) -> Answer {
        let mut req = Request::put("/api/config").header("user-agent", "dcontroller-test");
        if let Some(tag) = if_match {
            req = req.header("if-match", tag);
        }
        self.send(req.body(Body::from(body.to_string())).unwrap())
            .await
    }

    fn assert_untouched(&self) {
        assert_eq!(self.obs.scene().writes, vec![], "nothing may be written");
        assert!(!self.saved().exists(), "nothing may be saved");
    }
}

#[tokio::test]
async fn the_config_is_what_obs_runs_on_with_a_tag_that_follows_it() {
    let rig = Rig::new(strih()).await;
    let first = rig.get("/api/config").await;
    assert_eq!(first.code, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body, strih_config());
    let tag = first.etag.expect("an ETag");
    assert_eq!(
        rig.get("/api/config").await.etag.as_deref(),
        Some(tag.as_str())
    );

    // the operator picks another camera in OBS: the config says so and the tag is another
    rig.obs
        .scene()
        .jxs
        .get_mut("JXS cam2 src")
        .unwrap()
        .insert("jxs_port".into(), json!(7003));
    let picked = rig.get("/api/config").await;
    assert_eq!(picked.body["inputs"]["JXS cam2 src"]["port"], 7003);
    assert_ne!(picked.etag.unwrap(), tag);
}

#[tokio::test]
async fn a_value_out_of_its_range_in_obs_reads_as_what_the_input_makes_of_it() {
    let mut s = strih();
    let cam = s.jxs.get_mut("JXS cam2 src").unwrap();
    cam.insert("jxs_port".into(), json!(70000));
    cam.insert("jxs_camera".into(), json!(300));
    cam.insert("jxs_max_bpp".into(), json!(13));
    cam.insert("genlock_latency_ms_src".into(), json!(1));
    cam.insert("jxs_sender".into(), json!(" 10.77.9.62 "));
    let rig = Rig::new(s).await;
    let got = rig.get("/api/config").await;
    assert_eq!(
        got.body["inputs"]["JXS cam2 src"],
        json!({"port": 7000, "camera": 0, "sender": "10.77.9.62", "pin_ms": 3, "max_bpp": 0})
    );
}

#[tokio::test]
async fn a_change_reaches_obs_is_saved_and_read_back() {
    let rig = Rig::new(strih()).await;
    let tag = rig.get("/api/config").await.etag.unwrap();
    let mut want = strih_config();
    want["inputs"]["JXS cam3 src"] =
        json!({"port": 7004, "camera": 4, "sender": "10.77.9.64", "pin_ms": 36, "max_bpp": 4});
    want["program_audio_offset_ms"] = json!(-20);

    let done = rig.put(&want, Some(&tag)).await;
    assert_eq!(done.code, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body, want);
    let after = rig.get("/api/config").await;
    assert_eq!(after.body, want);
    assert_eq!(after.etag, done.etag);
    assert_ne!(done.etag.unwrap(), tag);
    assert_eq!(rig.saved_json(), want);

    // one write per thing that differs, nothing to the other camera, its other settings kept
    let scene = rig.obs.scene();
    assert_eq!(
        scene.writes,
        vec![
            (
                "SetInputSettings".to_string(),
                json!({"inputName": "JXS cam3 src", "overlay": true, "inputSettings": {
                    "jxs_port": 7004, "jxs_camera": 4, "jxs_sender": "10.77.9.64",
                    "genlock_latency_ms_src": 36, "jxs_max_bpp": 4}})
            ),
            (
                "SetInputAudioSyncOffset".to_string(),
                json!({"inputName": "ASIO zvuk", "inputAudioSyncOffset": -20})
            ),
        ]
    );
    assert_eq!(scene.jxs["JXS cam3 src"]["jxs_hold_ms"], 27);
}

#[tokio::test]
async fn a_config_equal_to_obs_is_saved_and_writes_nothing() {
    let rig = Rig::new(strih()).await;
    let done = rig.put(&strih_config(), None).await;
    assert_eq!(done.code, StatusCode::OK, "{}", done.body);
    assert_eq!(rig.obs.scene().writes, vec![]);
    assert_eq!(rig.saved_json(), strih_config());
}

#[tokio::test]
async fn a_stale_tag_is_412_and_changes_nothing() {
    let rig = Rig::new(strih()).await;
    let tag = rig.get("/api/config").await.etag.unwrap();
    rig.obs
        .scene()
        .jxs
        .get_mut("JXS cam2 src")
        .unwrap()
        .insert("jxs_port".into(), json!(7009));
    let r = rig.put(&strih_config(), Some(&tag)).await;
    assert_eq!(r.code, StatusCode::PRECONDITION_FAILED);
    assert!(!r.error().is_empty());
    rig.assert_untouched();
    // a list with the live tag, and `*`, are both good
    let now = rig.get("/api/config").await.etag.unwrap();
    let live = rig.get("/api/config").await.body;
    for m in [format!("\"x\", {now}"), "*".into()] {
        assert_eq!(rig.put(&live, Some(&m)).await.code, StatusCode::OK, "{m}");
    }
}

/// OBS on air, recording, and both, with the word a refusal names it by.
fn on_air() -> [(Scene, &'static str); 3] {
    [
        (true, false, "streams"),
        (false, true, "records"),
        (true, true, "streams"),
    ]
    .map(|(streaming, recording, word)| {
        let mut s = strih();
        (s.streaming, s.recording) = (streaming, recording);
        (s, word)
    })
}

#[tokio::test]
async fn no_input_changes_while_obs_streams_or_records() {
    for offset in [34, 35] {
        for (scene, word) in on_air() {
            let rig = Rig::new(scene).await;
            let mut want = strih_config();
            want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
            want["program_audio_offset_ms"] = json!(offset);
            let r = rig.put(&want, None).await;
            assert_eq!(r.code, StatusCode::BAD_REQUEST);
            assert!(r.error().contains(word), "{}", r.error());
            rig.assert_untouched();
            assert_eq!(rig.get("/api/config").await.body, strih_config());
        }
    }
}

/// obs#226: a late sound of the running broadcast is put right without a stop.
#[tokio::test]
async fn the_offset_alone_changes_while_obs_streams_or_records() {
    for (scene, _) in on_air() {
        let rig = Rig::new(scene).await;
        let tag = rig.get("/api/config").await.etag.unwrap();
        let mut want = strih_config();
        want["program_audio_offset_ms"] = json!(-46);
        let done = rig.put(&want, Some(&tag)).await;
        assert_eq!(done.code, StatusCode::OK, "{}", done.body);
        assert_eq!(done.body, want);
        assert_eq!(rig.get("/api/config").await.body, want);
        assert_eq!(rig.saved_json(), want, "kept for the next launch");
        assert_eq!(
            rig.obs.scene().writes,
            vec![(
                "SetInputAudioSyncOffset".to_string(),
                json!({"inputName": "ASIO zvuk", "inputAudioSyncOffset": -46})
            )],
            "no picture input is touched"
        );
    }
}

/// A save of what OBS already has is no change of an input: it is taken on air and writes nothing.
#[tokio::test]
async fn a_config_equal_to_obs_is_taken_on_air() {
    for (scene, _) in on_air() {
        let rig = Rig::new(scene).await;
        let done = rig.put(&strih_config(), None).await;
        assert_eq!(done.code, StatusCode::OK, "{}", done.body);
        assert_eq!(rig.obs.scene().writes, vec![]);
        assert_eq!(rig.saved_json(), strih_config());
    }
}

/// The new offset is in OBS already when the save fails: it goes back, also when an input the save
/// is not about has gone meanwhile.
#[tokio::test]
async fn an_offset_that_reached_obs_goes_back_when_the_save_fails() {
    let mut s = strih();
    s.streaming = true;
    s.meanwhile = Some(|s| {
        s.jxs.remove("JXS cam3 src");
        s.refuse_request = Some("GetInputAudioSyncOffset");
    });
    let rig = Rig::new(s).await;
    let mut want = strih_config();
    want["program_audio_offset_ms"] = json!(35);
    let r = rig.put(&want, None).await;
    assert_eq!(r.code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.error().contains("taken back"), "{}", r.error());
    let set = |ms: i64| {
        (
            "SetInputAudioSyncOffset".to_string(),
            json!({"inputName": "ASIO zvuk", "inputAudioSyncOffset": ms}),
        )
    };
    assert_eq!(rig.obs.scene().writes, vec![set(35), set(34)]);
    assert!(!rig.saved().exists());
}

/// The sound input is renamed in the moment of the save: the new offset went with it, and the answer
/// must not say that the old one is back.
#[tokio::test]
async fn an_offset_that_cannot_go_back_is_named() {
    let mut s = strih();
    s.meanwhile = Some(|s| {
        s.audio.remove("ASIO zvuk");
    });
    let rig = Rig::new(s).await;
    let mut want = strih_config();
    want["program_audio_offset_ms"] = json!(35);
    let r = rig.put(&want, None).await;
    assert_eq!(r.code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.error().contains("could not be put back"), "{}", r.error());
}

/// The seeding renames the sound input aside for a moment: a save about a camera does not mind.
#[tokio::test]
async fn a_sound_input_gone_during_a_change_of_a_camera_fails_nothing() {
    let mut s = strih();
    s.meanwhile = Some(|s| {
        s.audio.clear();
    });
    let rig = Rig::new(s).await;
    let mut want = strih_config();
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    let done = rig.put(&want, None).await;
    assert_eq!(done.code, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body["inputs"], want["inputs"]);
    assert_eq!(rig.saved_json(), want);
}

/// A pick on the very input whose pin a save changes: both hold.
#[tokio::test]
async fn a_pick_during_a_change_of_the_same_input_stays() {
    let mut s = strih();
    s.meanwhile = Some(pick_camera_9);
    let rig = Rig::new(s).await;
    let mut want = strih_config();
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    let done = rig.put(&want, None).await;
    assert_eq!(done.code, StatusCode::OK, "{}", done.body);
    want["inputs"]["JXS cam2 src"]["port"] = json!(7009);
    want["inputs"]["JXS cam2 src"]["camera"] = json!(9);
    assert_eq!(done.body, want);
    assert_eq!(rig.get("/api/config").await.body, want);
}

/// A pick that takes the very port a save sets: the save fails, and nothing of the pick goes back.
#[tokio::test]
async fn a_failed_change_leaves_a_pick_whole() {
    let mut s = strih();
    s.meanwhile = Some(pick_camera_9);
    // the pick's port comes after the write: OBS keeps the pick's, not the save's
    s.ignore_write = Some("JXS cam2 src".into());
    let rig = Rig::new(s).await;
    let mut want = strih_config();
    want["inputs"]["JXS cam2 src"]["port"] = json!(7004);
    let r = rig.put(&want, None).await;
    assert_eq!(r.code, StatusCode::INTERNAL_SERVER_ERROR);
    let mut live = strih_config();
    live["inputs"]["JXS cam2 src"]["port"] = json!(7009);
    live["inputs"]["JXS cam2 src"]["camera"] = json!(9);
    let scene = rig.obs.scene().writes.clone();
    assert_eq!(scene.len(), 1, "only the save's own write: {scene:?}");
    assert_eq!(rig.get("/api/config").await.body, live);
}

fn pick_camera_9(s: &mut Scene) {
    let cam = s.jxs.get_mut("JXS cam2 src").unwrap();
    cam.insert("jxs_port".into(), json!(7009));
    cam.insert("jxs_camera".into(), json!(9));
}

/// obs#226: an operator's pick in the moment of the save stays, whether the save succeeds or not.
#[tokio::test]
async fn a_pick_during_a_change_of_the_offset_stays() {
    for fails in [false, true] {
        let mut s = strih();
        s.streaming = true;
        s.meanwhile = Some(pick_camera_9);
        s.ignore_write = fails.then(|| "ASIO zvuk".into());
        let rig = Rig::new(s).await;
        let mut want = strih_config();
        want["program_audio_offset_ms"] = json!(35);
        let done = rig.put(&want, None).await;

        let mut live = if fails { strih_config() } else { want };
        live["inputs"]["JXS cam2 src"]["port"] = json!(7009);
        live["inputs"]["JXS cam2 src"]["camera"] = json!(9);
        if fails {
            assert_eq!(done.code, StatusCode::INTERNAL_SERVER_ERROR);
            assert!(done.error().contains("read back"), "{}", done.error());
        } else {
            assert_eq!(done.code, StatusCode::OK, "{}", done.body);
            assert_eq!(done.body, live, "the answer is what OBS runs on");
        }
        assert_eq!(rig.get("/api/config").await.body, live);
        let scene = rig.obs.scene();
        assert!(
            scene
                .writes
                .iter()
                .all(|(kind, _)| kind == "SetInputAudioSyncOffset"),
            "{:?}",
            scene.writes
        );
    }
}

#[tokio::test]
async fn a_refused_config_names_its_field_and_changes_nothing() {
    let rig = Rig::new(strih()).await;
    let cam = "/inputs/JXS cam2 src";
    let cases: Vec<(&str, Value, &str)> = vec![
        ("/version", json!(2), "version"),
        (
            "/program_audio_offset_ms",
            json!(-951),
            "program_audio_offset_ms",
        ),
        (
            "/program_audio_offset_ms",
            json!(20001),
            "program_audio_offset_ms",
        ),
        (
            "/program_audio_offset_ms",
            json!(1.5),
            "program_audio_offset_ms",
        ),
        (
            "/inputs/JXS cam2 src/port",
            json!(0),
            "inputs.JXS cam2 src.port",
        ),
        (
            "/inputs/JXS cam2 src/port",
            json!(65536),
            "inputs.JXS cam2 src.port",
        ),
        (
            "/inputs/JXS cam2 src/port",
            json!("7002"),
            "inputs.JXS cam2 src.port",
        ),
        (
            "/inputs/JXS cam2 src/camera",
            json!(256),
            "inputs.JXS cam2 src.camera",
        ),
        (
            "/inputs/JXS cam2 src/pin_ms",
            json!(2),
            "inputs.JXS cam2 src.pin_ms",
        ),
        (
            "/inputs/JXS cam2 src/pin_ms",
            json!(2001),
            "inputs.JXS cam2 src.pin_ms",
        ),
        (
            "/inputs/JXS cam2 src/max_bpp",
            json!(13),
            "inputs.JXS cam2 src.max_bpp",
        ),
        (
            "/inputs/JXS cam2 src/sender",
            json!("cam2.lan"),
            "inputs.JXS cam2 src.sender",
        ),
        (
            "/inputs/JXS cam2 src/sender",
            json!("10.77.9.062"),
            "inputs.JXS cam2 src.sender",
        ),
        ("/inputs", json!([]), "inputs"),
        (
            "/inputs/JXS cam2 src/sender",
            json!("0.0.0.0"),
            "inputs.JXS cam2 src.sender",
        ),
        // one port = one input: camera-box's launch seeding refuses the whole seed otherwise
        (
            "/inputs/JXS cam3 src/port",
            json!(7002),
            "inputs.JXS cam3 src.port",
        ),
        (cam, json!(null), "inputs.JXS cam2 src"),
    ];
    for (at, value, field) in cases {
        let mut c = strih_config();
        *c.pointer_mut(at).unwrap() = value.clone();
        let r = rig.put(&c, None).await;
        assert_eq!(r.code, StatusCode::BAD_REQUEST, "{at} = {value}");
        assert!(
            r.error().starts_with(&format!("{field} ")),
            "{at} = {value}: {}",
            r.error()
        );
    }
    // a key that is missing, and one nobody knows, at every level
    for (at, key) in [
        ("", "version"),
        ("", "inputs"),
        ("", "program_audio_offset_ms"),
        ("/inputs", "JXS cam3 src"),
        (cam, "sender"),
    ] {
        let mut c = strih_config();
        let level = c.pointer_mut(at).unwrap().as_object_mut().unwrap();
        level.remove(key).unwrap();
        let r = rig.put(&c, None).await;
        assert_eq!(r.code, StatusCode::BAD_REQUEST, "without {key}");
        assert!(r.error().contains(key), "{}", r.error());

        let mut c = strih_config();
        c.pointer_mut(at).unwrap()["surprise"] = json!(1);
        let r = rig.put(&c, None).await;
        assert_eq!(r.code, StatusCode::BAD_REQUEST, "surprise in {at:?}");
        assert!(r.error().contains("surprise"), "{}", r.error());
    }
    let r = rig
        .send(Request::put("/api/config").body(Body::from("{")).unwrap())
        .await;
    assert_eq!(r.code, StatusCode::BAD_REQUEST);
    rig.assert_untouched();
}

#[tokio::test]
async fn a_write_obs_refuses_puts_the_old_values_and_file_back() {
    let rig = Rig::new(strih()).await;
    assert_eq!(rig.put(&strih_config(), None).await.code, StatusCode::OK);
    rig.obs.scene().refuse_write = Some("JXS cam3 src".into());
    let mut want = strih_config();
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    want["inputs"]["JXS cam3 src"]["pin_ms"] = json!(36);
    let r = rig.put(&want, None).await;
    assert_eq!(r.code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.error().contains("JXS cam3 src"), "{}", r.error());
    assert_eq!(rig.get("/api/config").await.body, strih_config());
    assert_eq!(rig.saved_json(), strih_config());
}

#[tokio::test]
async fn a_write_obs_does_not_keep_is_no_success_and_leaves_no_saved_file() {
    let rig = Rig::new(strih()).await;
    rig.obs.scene().ignore_write = Some("JXS cam3 src".into());
    let mut want = strih_config();
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    want["inputs"]["JXS cam3 src"]["pin_ms"] = json!(36);
    let r = rig.put(&want, None).await;
    assert_eq!(r.code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.error().contains("read back"), "{}", r.error());
    assert_eq!(rig.get("/api/config").await.body, strih_config());
    assert!(!rig.saved().exists());
}

#[tokio::test]
async fn a_config_that_cannot_be_saved_does_not_reach_obs() {
    let rig = Rig::with(strih(), |c| {
        let plain = c.scenes_seed.with_file_name("plain");
        std::fs::write(&plain, "x").unwrap();
        c.config_file = plain.join("config.json");
    })
    .await;
    let mut want = strih_config();
    want["program_audio_offset_ms"] = json!(35);
    let r = rig.put(&want, None).await;
    assert_eq!(r.code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.error().contains("saved"), "{}", r.error());
    assert_eq!(rig.obs.scene().writes, vec![]);
}

#[tokio::test]
async fn without_obs_or_with_a_password_the_answer_is_503() {
    let gone = Rig::with(strih(), |c| c.obs_websocket = "127.0.0.1:1".into()).await;
    let mut s = strih();
    s.auth = true;
    let locked = Rig::new(s).await;
    for (rig, word) in [(&gone, "127.0.0.1:1"), (&locked, "password")] {
        for r in [
            rig.get("/api/config").await,
            rig.get("/api/schema").await,
            rig.put(&strih_config(), None).await,
        ] {
            assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE);
            assert!(r.error().contains(word), "{}", r.error());
        }
        assert!(!rig.saved().exists());
    }
}

#[tokio::test]
async fn a_box_without_a_program_audio_input_has_no_offset() {
    let rig = Rig::with(strih(), |c| {
        c.scenes_seed = c.scenes_seed.with_extension("no")
    })
    .await;
    let mut want = strih_config();
    want.as_object_mut()
        .unwrap()
        .remove("program_audio_offset_ms");
    assert_eq!(rig.get("/api/config").await.body, want);
    let r = rig.put(&strih_config(), None).await;
    assert_eq!(r.code, StatusCode::BAD_REQUEST);
    assert!(r.error().starts_with("program_audio_offset_ms "));
    assert_eq!(rig.put(&want, None).await.code, StatusCode::OK);
    let schema = rig.get("/api/schema").await.body;
    assert!(schema["properties"]
        .get("program_audio_offset_ms")
        .is_none());
}

#[tokio::test]
async fn the_schema_describes_every_key_of_the_config() {
    let rig = Rig::new(strih()).await;
    let r = rig.get("/api/schema").await;
    assert_eq!(r.code, StatusCode::OK);
    fn check(schema: &Value, value: &Value, at: &str) {
        assert!(schema["title"].is_string(), "{at} has no title");
        match value {
            Value::Object(o) => {
                assert_eq!(schema["type"], "object", "{at}");
                assert_eq!(schema["additionalProperties"], false, "{at}");
                let props = schema["properties"].as_object().unwrap();
                let names: Vec<_> = props.keys().collect();
                assert_eq!(names, o.keys().collect::<Vec<_>>(), "{at}");
                assert_eq!(schema["required"].as_array().unwrap().len(), o.len());
                for (k, v) in o {
                    check(&props[k], v, &format!("{at}.{k}"));
                }
            }
            Value::String(_) => assert_eq!(schema["type"], "string", "{at}"),
            _ => assert_eq!(schema["type"], "integer", "{at}"),
        }
    }
    check(&r.body, &strih_config(), "config");
    let cam = &r.body["properties"]["inputs"]["properties"]["JXS cam2 src"]["properties"];
    assert_eq!(cam["pin_ms"]["unit"], "ms");
    assert_eq!(cam["pin_ms"]["minimum"], 3);
    assert_eq!(cam["pin_ms"]["maximum"], 2000);
    // obs#226: only the offset may be saved on air, and dcontroller offers its button by this mark
    let marks = r.body.to_string().matches("x-live").count();
    assert_eq!(marks, 1);
    assert_eq!(
        r.body["properties"]["program_audio_offset_ms"]["x-live"],
        true
    );
}

#[tokio::test]
async fn a_change_takes_the_token_and_waits_for_no_other_change() {
    let rig = Rig::with(strih(), |c| c.token = Some("secret".into())).await;
    let r = rig.put(&strih_config(), None).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    rig.assert_untouched();

    let rig = Rig::new(strih()).await;
    std::fs::create_dir_all(rig.saved().parent().unwrap()).unwrap();
    let lock = obs_rig::state::try_lock(&rig.svc.cfg.state_file)
        .unwrap()
        .unwrap();
    let r = rig.put(&strih_config(), None).await;
    assert_eq!(r.code, StatusCode::CONFLICT);
    rig.assert_untouched();
    drop(lock);
    assert_eq!(rig.put(&strih_config(), None).await.code, StatusCode::OK);
}

#[tokio::test]
async fn a_broken_saved_config_is_a_problem_in_the_status() {
    let rig = Rig::new(strih()).await;
    assert_eq!(rig.get("/api/status").await.body["health"], "ok");
    std::fs::create_dir_all(rig.saved().parent().unwrap()).unwrap();
    std::fs::write(rig.saved(), "{").unwrap();
    let s = rig.get("/api/status").await.body;
    assert_eq!(s["health"], "warn");
    assert!(s["problems"][0].as_str().unwrap().contains("config.json"));
}

fn seeded(args: &[&std::path::Path]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_obs-rig"))
        .arg("seeded")
        .arg("--config-file")
        .args(args)
        .output()
        .unwrap()
}

/// What camera-box's launch seeding gets: the seed until something is saved, then the saved values
/// over the inputs the seed declares.
#[tokio::test]
async fn the_seed_holds_until_a_config_is_saved_and_then_carries_it() {
    let rig = Rig::new(strih()).await;
    let jxs = rig.dir.path().join("jxs-seed.json");
    let seed = json!({"issue": 1387, "inputs": [
        {"name": "JXS cam3 src", "scene": "JXS cam3", "label": "Kamera 3", "settings": {
            "jxs_port": 7003, "jxs_camera": 3, "jxs_max_bpp": 0, "jxs_hold_ms": 27,
            "jxs_sender": "10.77.9.63", "genlock_fifo": true, "genlock_latency_ms_src": 70}},
        {"name": "JXS cam9 src", "scene": "JXS cam9", "settings": {"jxs_port": 7009}},
    ]});
    std::fs::write(&jxs, seed.to_string()).unwrap();
    let scenes = rig.svc.cfg.scenes_seed.clone();
    let print = |file: &std::path::Path| {
        let out = seeded(&[&rig.saved(), file]);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(print(&jxs), seed);

    let mut want = strih_config();
    want["inputs"]["JXS cam3 src"] =
        json!({"port": 7004, "camera": 4, "sender": "10.77.9.64", "pin_ms": 36, "max_bpp": 4});
    want["program_audio_offset_ms"] = json!(120);
    assert_eq!(rig.put(&want, None).await.code, StatusCode::OK);

    let mut over = seed.clone();
    over["inputs"][0]["settings"] = json!({
        "jxs_port": 7004, "jxs_camera": 4, "jxs_max_bpp": 4, "jxs_hold_ms": 27,
        "jxs_sender": "10.77.9.64", "genlock_fifo": true, "genlock_latency_ms_src": 36});
    assert_eq!(print(&jxs), over);
    assert_eq!(
        print(&scenes),
        json!({"mode": "update-only", "program_audio_input": "ASIO zvuk", "program_audio_sync_ms": 120})
    );

    // a seed that gained an input on a saved port: its seeder would refuse the mix whole, so the
    // input with the saved port goes back to the seed's camera and keeps its pin and cap
    let mut clash = seed.clone();
    clash["inputs"][1]["settings"]["jxs_port"] = json!(7004);
    let clashing = rig.dir.path().join("clash.json");
    std::fs::write(&clashing, clash.to_string()).unwrap();
    let mut mixed = clash.clone();
    mixed["inputs"][0]["settings"]["genlock_latency_ms_src"] = json!(36);
    mixed["inputs"][0]["settings"]["jxs_max_bpp"] = json!(4);
    assert_eq!(print(&clashing), mixed);
    let out = seeded(&[&rig.saved(), &clashing]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("7004"));

    // a seed that leaves the offset to OBS gets none
    let bare = rig.dir.path().join("bare.json");
    std::fs::write(&bare, r#"{"program_audio_input":"ASIO zvuk"}"#).unwrap();
    assert_eq!(print(&bare), json!({"program_audio_input": "ASIO zvuk"}));

    // a broken saved file must not keep OBS from its seed
    std::fs::write(rig.saved(), "{").unwrap();
    let out = seeded(&[&rig.saved(), &jxs]);
    assert!(out.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap(), seed);
    assert!(String::from_utf8_lossy(&out.stderr).contains("config.json"));
    // no seed is an error, and prints nothing a seeder could take for one
    let out = seeded(&[&rig.saved(), &rig.dir.path().join("none.json")]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

/// libobs reads 7002.0 as 7002 (obs_data_get_int), and obs-websocket keeps a float a float.
#[tokio::test]
async fn a_float_in_obs_reads_as_the_number_the_input_runs_on() {
    let mut s = strih();
    let cam = s.jxs.get_mut("JXS cam2 src").unwrap();
    cam.insert("jxs_port".into(), json!(7002.0));
    cam.insert("genlock_latency_ms_src".into(), json!(70.0));
    let rig = Rig::new(s).await;
    assert_eq!(rig.get("/api/config").await.body, strih_config());
}

#[tokio::test]
async fn a_missing_program_audio_input_leaves_the_cameras_settable() {
    let mut s = strih();
    s.audio.clear();
    let rig = Rig::new(s).await;
    let mut want = strih_config();
    want.as_object_mut()
        .unwrap()
        .remove("program_audio_offset_ms");
    let got = rig.get("/api/config").await;
    assert_eq!(got.code, StatusCode::OK, "{}", got.body);
    assert_eq!(got.body, want);
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    let done = rig.put(&want, None).await;
    assert_eq!(done.code, StatusCode::OK, "{}", done.body);
}

/// The launch seeding renames the audio input aside for a moment, an operator may rename it: the
/// offset that was set must still be in the next launch's seed.
#[tokio::test]
async fn a_change_without_the_audio_input_keeps_the_saved_offset() {
    let rig = Rig::new(strih()).await;
    let mut want = strih_config();
    want["program_audio_offset_ms"] = json!(120);
    assert_eq!(rig.put(&want, None).await.code, StatusCode::OK);
    rig.obs.scene().audio.clear();
    let mut without = rig.get("/api/config").await.body;
    without["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    let done = rig.put(&without, None).await;
    assert_eq!(done.code, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body, without);
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    assert_eq!(rig.saved_json(), want);
}

/// The operator's Kamera pick puts two inputs on one port. The rest stays settable, the pick is
/// saved, and the seed made of it is one the seeder takes: it keeps a pick by itself.
#[tokio::test]
async fn a_pick_that_shares_a_port_keeps_the_rest_settable() {
    let mut s = strih();
    let cam = s.jxs.get_mut("JXS cam2 src").unwrap();
    cam.insert("jxs_port".into(), json!(7003));
    cam.insert("jxs_camera".into(), json!(3));
    cam.insert("jxs_sender".into(), json!("10.77.9.63"));
    let rig = Rig::new(s).await;
    let mut want = rig.get("/api/config").await.body;
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(40);
    want["program_audio_offset_ms"] = json!(35);
    let done = rig.put(&want, None).await;
    assert_eq!(done.code, StatusCode::OK, "{}", done.body);

    let file = rig.dir.path().join("jxs-seed.json");
    let entry = |name: &str, port: i64, pin: i64| {
        json!({"name": name, "settings": {"jxs_port": port, "jxs_camera": port - 7000,
            "jxs_sender": format!("10.77.9.6{}", port - 7000), "genlock_latency_ms_src": pin,
            "jxs_max_bpp": 0}})
    };
    let seed = |pin2| json!({"inputs": [entry("JXS cam2 src", 7002, pin2), entry("JXS cam3 src", 7003, 70)]});
    std::fs::write(&file, seed(70).to_string()).unwrap();
    let out = seeded(&[&rig.saved(), &file]);
    assert!(out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        seed(40)
    );
}

#[tokio::test]
async fn an_obs_that_says_nothing_is_503_in_bounded_time() {
    let mut s = strih();
    s.silent = true;
    let rig = Rig::new(s).await;
    let r = tokio::time::timeout(obs_rig::obs::STEP_LIMIT * 2, rig.get("/api/config"))
        .await
        .expect("the read must end by itself");
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE);
}

/// The client hangs up and systemd stops the service while a change runs: it is finished first.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_is_finished_though_the_client_and_the_service_go() {
    use tokio::io::AsyncWriteExt;
    let mut s = strih();
    s.delay = std::time::Duration::from_millis(100);
    let rig = Rig::new(s).await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = tokio::process::Command::new(env!("CARGO_BIN_EXE_obs-rig"))
        .args(["serve", "--listen", &format!("127.0.0.1:{port}")])
        .args(["--unit", "strih-obs.service", "--machine-name", "strih-snv"])
        .args(["--machine-address", "10.77.9.22", "--obs-websocket"])
        .arg(&rig.obs.addr)
        .arg("--state-file")
        .arg(&rig.svc.cfg.state_file)
        .arg("--scenes-seed")
        .arg(&rig.svc.cfg.scenes_seed)
        .arg("--systemctl")
        .arg(&rig.svc.cfg.unit.systemctl)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut want = strih_config();
    want["inputs"]["JXS cam2 src"]["pin_ms"] = json!(36);
    want["inputs"]["JXS cam3 src"]["pin_ms"] = json!(36);
    let body = want.to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    // again while it is not up yet, or its first reconcile holds the lock
    while rig.obs.scene().writes.is_empty() {
        assert!(std::time::Instant::now() < deadline, "no write reached OBS");
        if let Ok(mut c) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
            let head = format!(
                "PUT /api/config HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            c.write_all((head + &body).as_bytes()).await.unwrap();
            let again = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while rig.obs.scene().writes.is_empty() && std::time::Instant::now() < again {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // the connection is closed, the first of the two writes is on its way
    let pid = server.id().unwrap().to_string();
    assert!(std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    let ended = tokio::time::timeout(std::time::Duration::from_secs(20), server.wait())
        .await
        .expect("the service must stop")
        .unwrap();
    assert!(ended.success(), "{ended}");
    rig.obs.scene().delay = Default::default();
    assert_eq!(rig.get("/api/config").await.body, want);
    assert_eq!(rig.saved_json(), want);
}
