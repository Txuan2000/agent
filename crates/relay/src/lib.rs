//! agent-relay: the meeting point between `agent` (`/rc`) and a phone.
//!
//! - `GET /` serves the remote-control web page (the Android app is a WebView on it).
//! - `GET /ws` is a WebSocket. A peer first sends `{"t":"join","room":R,"role":"agent"|"client"}`;
//!   `R` is the hex SHA-256 of the session token, so the relay never learns the token. Then
//!   `{"t":"send","to":ID,"data":...}` is forwarded to that peer of the same room as
//!   `{"t":"msg","from":ID,"data":...}`. The relay never reads `data`: it carries WebRTC signaling
//!   (offer/answer/ICE) and, when P2P cannot connect, application messages encrypted end to end
//!   with a key derived from the token.
//! - The agent is told `{"t":"peer","id":..}` / `{"t":"left","id":..}`; clients get
//!   `{"t":"agent","online":bool}`. Every peer gets `{"t":"joined","id":..}` first.
//!
//! Configured by `relay.yml` (see [`config`]; default 0.0.0.0:8084: phones on the LAN reach it
//! directly; put a TLS proxy in front of it for access from outside). It holds no secrets: rooms are
//! token hashes and relayed messages are end-to-end encrypted.

pub mod config;
pub use config::Config;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// The remote-control page (also what the Android app shows).
pub const INDEX: &str = include_str!("../web/index.html");
/// SHA-256 / AES-GCM in plain JS for pages without WebCrypto (plain-HTTP LAN relays).
const JSCRYPTO: &str = include_str!("../web/jscrypto.js");
const AGENT: &str = "agent";

type Tx = mpsc::UnboundedSender<Message>;

#[derive(Default)]
struct Room {
    agent: Option<Tx>,
    clients: HashMap<String, Tx>,
}

struct Relay {
    rooms: Mutex<HashMap<String, Room>>,
    next: AtomicU64,
    config: Config,
}

fn text(v: Value) -> Message {
    Message::Text(v.to_string().into())
}

/// A room name is a hex SHA-256 (64 lowercase hex digits).
fn valid_room(r: &str) -> bool {
    r.len() == 64 && r.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Serves the relay with the default config on `listener` until the process ends (tests).
pub async fn serve(listener: tokio::net::TcpListener) {
    if let Err(e) = axum::serve(listener, app()).await {
        eprintln!("agent-relay: {e}");
    }
}

pub fn app() -> Router {
    app_with(Config::default())
}

pub fn app_with(config: Config) -> Router {
    let relay = Arc::new(Relay { rooms: Mutex::new(HashMap::new()), next: AtomicU64::new(0), config });
    Router::new()
        .route("/", get(|| async { Html(INDEX) }))
        .route("/health", get(|| async { "ok" }))
        .route("/jscrypto.js", get(|| async { ([(axum::http::header::CONTENT_TYPE, "text/javascript; charset=utf-8")], JSCRYPTO) }))
        .route("/.well-known/assetlinks.json", get(assetlinks))
        .route("/ws", get(ws))
        .with_state(relay)
}

/// Android App Links: with the app's signing-certificate fingerprint(s) in `relay.yml`
/// (`android.sha256_cert_fingerprints`, printed by android/build.sh) QR links open the app directly.
async fn assetlinks(State(relay): State<Arc<Relay>>) -> impl IntoResponse {
    let fps = &relay.config.android_fingerprints;
    let body = json!([{
        "relation": ["delegate_permission/common.handle_all_urls"],
        "target": { "namespace": "android_app", "package_name": "dev.dng.agentrc", "sha256_cert_fingerprints": fps }
    }]);
    ([(axum::http::header::CONTENT_TYPE, "application/json")], body.to_string())
}

async fn ws(upgrade: WebSocketUpgrade, State(relay): State<Arc<Relay>>) -> impl IntoResponse {
    upgrade.max_message_size(relay.config.max_message_bytes).on_upgrade(move |socket| peer(socket, relay))
}

async fn peer(socket: WebSocket, relay: Arc<Relay>) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    // writer: queued messages plus a ping every 30 s (Cloudflare drops idle sockets after 100 s)
    let writer = tokio::spawn(async move {
        // first ping after 30 s, not at once: a browser answers it with a pong before its join
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(30), Duration::from_secs(30));
        loop {
            tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => if sink.send(m).await.is_err() { break },
                    None => break,
                },
                _ = ping.tick() => if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break },
            }
        }
    });

    // The first text message must be a join, within 10 s (pings/pongs before it don't count).
    let first = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                other => return other,
            }
        }
    })
    .await;
    let Ok(Some(Ok(Message::Text(t)))) = first else { return finish(writer, tx) };
    let Ok(j) = serde_json::from_str::<Value>(&t) else { return finish(writer, tx) };
    let (Some(room), Some(role)) = (j["room"].as_str(), j["role"].as_str()) else { return finish(writer, tx) };
    if j["t"] != "join" || !valid_room(room) || !matches!(role, "agent" | "client") {
        let _ = tx.send(text(json!({ "t": "error", "error": "bad join" })));
        return finish(writer, tx);
    }
    let room = room.to_string();
    let id = if role == "agent" { AGENT.to_string() } else { format!("c{}", relay.next.fetch_add(1, Ordering::Relaxed)) };
    if let Err(e) = relay.join(&room, &id, tx.clone()) {
        let _ = tx.send(text(json!({ "t": "error", "error": e })));
        return finish(writer, tx);
    }

    while let Some(Ok(m)) = stream.next().await {
        let Message::Text(t) = m else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
        if v["t"] != "send" {
            continue;
        }
        let Some(to) = v["to"].as_str() else { continue };
        // clients may only talk to the agent; the agent to any client of its room
        if id != AGENT && to != AGENT {
            continue;
        }
        relay.forward(&room, to, text(json!({ "t": "msg", "from": id, "data": v["data"] })));
    }
    relay.leave(&room, &id, &tx);
    finish(writer, tx);
}

fn finish(writer: tokio::task::JoinHandle<()>, tx: Tx) {
    drop(tx);
    // let queued messages (e.g. an error) go out, then the writer ends with the channel
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    });
}

impl Relay {
    fn join(&self, room: &str, id: &str, tx: Tx) -> Result<(), &'static str> {
        let mut rooms = self.rooms.lock().unwrap();
        if !rooms.contains_key(room) && rooms.len() >= self.config.max_rooms {
            return Err("relay full");
        }
        let r = rooms.entry(room.to_string()).or_default();
        let _ = tx.send(text(json!({ "t": "joined", "id": id })));
        if id == AGENT {
            // a restarted agent replaces the old connection
            if let Some(old) = r.agent.replace(tx.clone()) {
                let _ = old.send(text(json!({ "t": "error", "error": "replaced by a new agent connection" })));
                let _ = old.send(Message::Close(None));
            }
            for (cid, c) in &r.clients {
                let _ = c.send(text(json!({ "t": "agent", "online": true })));
                let _ = tx.send(text(json!({ "t": "peer", "id": cid })));
            }
        } else {
            if r.clients.len() >= self.config.max_clients_per_room {
                return Err("too many clients in this room");
            }
            r.clients.insert(id.to_string(), tx.clone());
            let _ = tx.send(text(json!({ "t": "agent", "online": r.agent.is_some() })));
            if let Some(a) = &r.agent {
                let _ = a.send(text(json!({ "t": "peer", "id": id })));
            }
        }
        Ok(())
    }

    fn forward(&self, room: &str, to: &str, m: Message) {
        let rooms = self.rooms.lock().unwrap();
        let Some(r) = rooms.get(room) else { return };
        let target = if to == AGENT { r.agent.as_ref() } else { r.clients.get(to) };
        if let Some(t) = target {
            let _ = t.send(m);
        }
    }

    fn leave(&self, room: &str, id: &str, tx: &Tx) {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(r) = rooms.get_mut(room) else { return };
        if id == AGENT {
            // only if this connection is still the room's agent (not already replaced)
            if r.agent.as_ref().is_some_and(|a| a.same_channel(tx)) {
                r.agent = None;
                for c in r.clients.values() {
                    let _ = c.send(text(json!({ "t": "agent", "online": false })));
                }
            }
        } else if r.clients.remove(id).is_some() {
            if let Some(a) = &r.agent {
                let _ = a.send(text(json!({ "t": "left", "id": id })));
            }
        }
        if r.agent.is_none() && r.clients.is_empty() {
            rooms.remove(room);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::Message as M;

    #[test]
    fn rooms_are_hashes() {
        assert!(valid_room(&"ab".repeat(32)));
        assert!(!valid_room("short") && !valid_room(&"AB".repeat(32)) && !valid_room(&"zz".repeat(32)));
    }

    async fn next_json(ws: &mut (impl StreamExt<Item = Result<M, tokio_tungstenite::tungstenite::Error>> + Unpin)) -> Value {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.expect("message in time").unwrap().unwrap();
            if let M::Text(t) = m {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn pong_before_join_is_ignored() {
        // Chromium answers an early ping before the page sends its join
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app()).await.unwrap() });
        let (mut phone, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        phone.send(M::Pong(Vec::new().into())).await.unwrap();
        phone.send(M::Text(json!({"t":"join","room":"0f".repeat(32),"role":"client"}).to_string().into())).await.unwrap();
        assert_eq!(next_json(&mut phone).await["t"], "joined");
    }

    #[tokio::test]
    async fn pairs_agent_and_client_and_forwards_both_ways() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app()).await.unwrap() });
        let url = format!("ws://{addr}/ws");
        let room = "0f".repeat(32);

        let (mut agent, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        agent.send(M::Text(json!({"t":"join","room":room,"role":"agent"}).to_string().into())).await.unwrap();
        assert_eq!(next_json(&mut agent).await["id"], "agent");

        let (mut phone, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        phone.send(M::Text(json!({"t":"join","room":room,"role":"client"}).to_string().into())).await.unwrap();
        let joined = next_json(&mut phone).await;
        let cid = joined["id"].as_str().unwrap().to_string();
        assert_eq!(next_json(&mut phone).await, json!({"t":"agent","online":true}));
        assert_eq!(next_json(&mut agent).await, json!({"t":"peer","id":cid}));

        phone.send(M::Text(json!({"t":"send","to":"agent","data":{"sdp":"x"}}).to_string().into())).await.unwrap();
        assert_eq!(next_json(&mut agent).await, json!({"t":"msg","from":cid,"data":{"sdp":"x"}}));
        agent.send(M::Text(json!({"t":"send","to":cid,"data":"cipher"}).to_string().into())).await.unwrap();
        assert_eq!(next_json(&mut phone).await, json!({"t":"msg","from":"agent","data":"cipher"}));

        // another room is isolated; a bad join is refused
        let (mut other, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        other.send(M::Text(json!({"t":"join","room":"nope","role":"client"}).to_string().into())).await.unwrap();
        assert_eq!(next_json(&mut other).await["t"], "error");

        drop(phone);
        assert_eq!(next_json(&mut agent).await, json!({"t":"left","id":cid}));
    }
}
