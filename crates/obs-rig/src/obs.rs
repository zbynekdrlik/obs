//! OBS over its own websocket (obs-websocket 5, loopback): the few requests the config needs
//! (obs#176). One session per API call; every step is bounded.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

/// The longest one connect or one answer may take. OBS answers in milliseconds.
pub const STEP_LIMIT: Duration = Duration::from_secs(5);

pub struct Session {
    ws: WebSocketStream<TcpStream>,
    next_id: u64,
}

impl Session {
    pub async fn open(addr: &str) -> Result<Session, String> {
        let connect = async {
            let tcp = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
            tokio_tungstenite::client_async(format!("ws://{addr}/"), tcp)
                .await
                .map(|(ws, _)| ws)
                .map_err(|e| e.to_string())
        };
        let ws = tokio::time::timeout(STEP_LIMIT, connect)
            .await
            .unwrap_or_else(|_| Err("no answer".into()))
            .map_err(|e| format!("OBS does not answer at {addr}: {e}"))?;
        let mut session = Session { ws, next_id: 0 };
        let hello = session.receive(0).await?;
        if hello.get("authentication").is_some() {
            return Err(format!(
                "OBS at {addr} asks for a password: its websocket must have none on a rig box"
            ));
        }
        session
            .send(json!({"op": 1, "d": {"rpcVersion": 1, "eventSubscriptions": 0}}))
            .await?;
        session.receive(2).await?;
        Ok(session)
    }

    /// One request; its `responseData`, `Null` when it has none.
    pub async fn request(&mut self, kind: &str, data: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id.to_string();
        self.send(
            json!({"op": 6, "d": {"requestType": kind, "requestId": id, "requestData": data}}),
        )
        .await
        .map_err(|e| format!("{kind}: {e}"))?;
        let mut d = self.receive(7).await.map_err(|e| format!("{kind}: {e}"))?;
        // one request at a time, so any other answer means the session is out of step
        if d["requestId"] != id.as_str() {
            return Err(format!("{kind}: OBS answered another request"));
        }
        let status = &d["requestStatus"];
        if status["result"] != true {
            return Err(format!(
                "{kind}: OBS refused it ({}): {}",
                status["code"],
                status["comment"].as_str().unwrap_or("no reason given")
            ));
        }
        Ok(d["responseData"].take())
    }

    async fn send(&mut self, v: Value) -> Result<(), String> {
        match tokio::time::timeout(STEP_LIMIT, self.ws.send(Message::text(v.to_string()))).await {
            Ok(sent) => sent.map_err(|e| format!("OBS's websocket: {e}")),
            Err(_) => Err("OBS's websocket takes nothing".into()),
        }
    }

    /// The `d` of the next message, which must be of type `op`.
    async fn receive(&mut self, op: i64) -> Result<Value, String> {
        let next = async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Text(t))) => return Ok(t),
                    Some(Ok(Message::Close(why))) => {
                        return Err(format!("OBS closed its websocket: {why:?}"))
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(format!("OBS's websocket: {e}")),
                    None => return Err("OBS closed its websocket".into()),
                }
            }
        };
        let text = tokio::time::timeout(STEP_LIMIT, next)
            .await
            .unwrap_or_else(|_| Err("OBS gave no answer".into()))?;
        let mut v: Value =
            serde_json::from_str(&text).map_err(|e| format!("OBS sent no JSON: {e}"))?;
        if v["op"] != op {
            return Err(format!("OBS sent message type {}, not {op}", v["op"]));
        }
        Ok(v["d"].take())
    }
}
