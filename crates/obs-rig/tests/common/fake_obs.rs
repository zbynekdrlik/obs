//! A fake OBS behind a real websocket: obs-websocket 5's handshake and the requests the service
//! uses, answered in the shapes read from strih-snv's OBS 32.2.0 on 22.12.2026.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio_tungstenite::tungstenite::Message;

pub const KIND: &str = "camera_box_jxs_source";

#[derive(Default)]
pub struct Scene {
    /// Input name -> its explicit settings (the defaults are not in them, as in OBS).
    pub jxs: BTreeMap<String, Map<String, Value>>,
    /// Audio input name -> its sync offset, ms.
    pub audio: BTreeMap<String, i64>,
    pub streaming: bool,
    pub recording: bool,
    /// The hello asks for a password.
    pub auth: bool,
    /// Refuse the next write to this input, once.
    pub refuse_write: Option<String>,
    /// Accept writes to this input and keep nothing of them.
    pub ignore_write: Option<String>,
    /// Refuse the next request of this type, once.
    pub refuse_request: Option<&'static str>,
    /// What the operator does in OBS just when the next write comes, once.
    pub meanwhile: Option<fn(&mut Scene)>,
    /// Take this long for every answer.
    pub delay: std::time::Duration,
    /// Take the connection and never say a word.
    pub silent: bool,
    /// Every write request, in order.
    pub writes: Vec<(String, Value)>,
}

#[derive(Clone)]
pub struct FakeObs {
    pub addr: String,
    scene: Arc<Mutex<Scene>>,
}

impl FakeObs {
    pub async fn start(scene: Scene) -> FakeObs {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let scene = Arc::new(Mutex::new(scene));
        let shared = scene.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(serve(tcp, shared.clone()));
            }
        });
        FakeObs { addr, scene }
    }

    pub fn scene(&self) -> MutexGuard<'_, Scene> {
        self.scene.lock().unwrap()
    }
}

async fn serve(tcp: tokio::net::TcpStream, scene: Arc<Mutex<Scene>>) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
        return;
    };
    if scene.lock().unwrap().silent {
        while ws.next().await.is_some() {}
        return;
    }
    let mut hello = json!({"op": 0, "d": {"obsStudioVersion": "32.2.0",
        "obsWebSocketVersion": "5.7.3", "rpcVersion": 1}});
    if scene.lock().unwrap().auth {
        hello["d"]["authentication"] = json!({"challenge": "c", "salt": "s"});
    }
    if ws.send(Message::text(hello.to_string())).await.is_err() {
        return;
    }
    while let Some(Ok(msg)) = ws.next().await {
        let Ok(text) = msg.to_text() else { continue };
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let answer = match v["op"].as_i64() {
            Some(1) => json!({"op": 2, "d": {"negotiatedRpcVersion": 1}}),
            Some(6) => {
                let kind = v["d"]["requestType"].as_str().unwrap().to_string();
                let result = answer(&mut scene.lock().unwrap(), &kind, &v["d"]["requestData"]);
                let mut d = json!({"requestType": kind, "requestId": v["d"]["requestId"]});
                match result {
                    Ok(data) => {
                        d["requestStatus"] = json!({"code": 100, "result": true});
                        if !data.is_null() {
                            d["responseData"] = data;
                        }
                    }
                    Err(comment) => {
                        d["requestStatus"] =
                            json!({"code": 600, "result": false, "comment": comment});
                    }
                }
                json!({"op": 7, "d": d})
            }
            _ => continue,
        };
        let delay = scene.lock().unwrap().delay;
        tokio::time::sleep(delay).await;
        if ws.send(Message::text(answer.to_string())).await.is_err() {
            return;
        }
    }
}

fn answer(s: &mut Scene, kind: &str, data: &Value) -> Result<Value, String> {
    let name = data["inputName"].as_str().unwrap_or("").to_string();
    let none = || format!("No source was found by the name of `{name}` within the canvas `Main`.");
    if kind.starts_with("Set") {
        s.writes.push((kind.to_string(), data.clone()));
        if let Some(act) = s.meanwhile.take() {
            act(s);
        }
        if s.refuse_write.as_deref() == Some(&name) {
            s.refuse_write = None;
            return Err("refused by the test".into());
        }
        if s.ignore_write.as_deref() == Some(&name) {
            return Ok(Value::Null);
        }
    }
    if s.refuse_request == Some(kind) {
        s.refuse_request = None;
        return Err("refused by the test".into());
    }
    match kind {
        "GetStreamStatus" => Ok(json!({"outputActive": s.streaming})),
        "GetRecordStatus" => Ok(json!({"outputActive": s.recording, "outputPaused": false})),
        "GetInputList" => {
            let of = |kind: &'static str, names: Vec<&String>| -> Vec<Value> {
                names
                    .into_iter()
                    .filter(|_| data["inputKind"].is_null() || data["inputKind"] == kind)
                    .map(|n| json!({"inputKind": kind, "unversionedInputKind": kind, "inputName": n}))
                    .collect()
            };
            let mut inputs = of(KIND, s.jxs.keys().collect());
            inputs.extend(of("dante_input", s.audio.keys().collect()));
            Ok(json!({ "inputs": inputs }))
        }
        "GetInputDefaultSettings" => Ok(json!({"defaultInputSettings": {
            "genlock_burn": false, "genlock_fifo": true, "genlock_grid": true,
            "genlock_latency_ms_src": 3, "jxs_camera": 0, "jxs_decoder_cores": "",
            "jxs_hold_ms": 0, "jxs_max_bpp": 0, "jxs_pick": "custom", "jxs_port": 7000,
            "jxs_sender": ""}})),
        "GetInputSettings" => s
            .jxs
            .get(&name)
            .map(|v| json!({"inputKind": KIND, "inputSettings": v}))
            .ok_or_else(none),
        "SetInputSettings" => {
            assert_eq!(
                data["overlay"], true,
                "a write must keep the input's other settings"
            );
            let input = s.jxs.get_mut(&name).ok_or_else(none)?;
            for (k, v) in data["inputSettings"].as_object().unwrap() {
                input.insert(k.clone(), v.clone());
            }
            Ok(Value::Null)
        }
        "GetInputAudioSyncOffset" => s
            .audio
            .get(&name)
            .map(|ms| json!({"inputAudioSyncOffset": ms}))
            .ok_or_else(none),
        "SetInputAudioSyncOffset" => {
            *s.audio.get_mut(&name).ok_or_else(none)? =
                data["inputAudioSyncOffset"].as_i64().unwrap();
            Ok(Value::Null)
        }
        other => Err(format!("the fake does not know {other}")),
    }
}
