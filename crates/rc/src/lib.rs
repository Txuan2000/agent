//! Remote control of an agent session from a phone, through an `agent-relay`.
//!
//! The agent never listens on a port: it connects out to the relay (`wss://…/ws`) and joins the
//! room `hex(sha256(token))`. A phone opens `https://<relay>/#t=<token>` (the token stays in the
//! URL fragment, so it never reaches any server), joins the same room and offers a WebRTC data
//! channel; once it opens, messages go phone <-> agent directly (DTLS). Until then, or when NAT
//! blocks P2P, they go through the relay encrypted with AES-256-GCM under
//! `sha256("agent-rc-key:" + token)`, so the relay only ever forwards ciphertext.
//!
//! The QR token pairs one phone, once: its first hello is answered with `{"kind":"rekey","t":..}`
//! (a fresh session token, sent only to that phone), and the agent moves to the new token's room.
//! The QR code then leads to an empty room; the phone reconnects with the token it was given.
//!
//! Application messages are JSON. Agent -> phone: agent events (`{"kind": ...}`), approval
//! requests (`{"kind":"approval","id":N,...}`), `{"kind":"hello_ack"}`. Phone -> agent:
//! `{"type":"hello"}` (replays the recent backlog), `{"type":"task","text":..}` (queued),
//! `{"type":"dequeue","index":N}`, `{"type":"cancel"}`, `{"type":"approve","id":N,"ok":bool}`,
//! `{"type":"model","name":..}`. The agent also sends `{"kind":"queue","items":[..]}` and
//! `{"kind":"models","items":[..],"current":..}` whenever they change and on hello.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as Ws;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceGatheringState, RTCIceServer,
    RTCPeerConnectionState, RTCSessionDescription,
};

/// Events kept for a phone that connects (or reconnects) later.
const BACKLOG: usize = 300;
/// How long an approval waits for the phone before counting as "no".
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(600);

/// Default STUN servers for finding a direct path through NAT.
pub const DEFAULT_STUN: &[&str] = &["stun:stun.cloudflare.com:3478", "stun:stun.l.google.com:19302"];

type WsStream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type Sink = futures_util::stream::SplitSink<WsStream, Ws>;

/// A running remote-control session.
/// Requests from the phone that the agent's main loop handles (tasks wait in [`Rc::next_task`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Switch the chat model (applied when no task runs).
    Model(String),
    /// A phone used the QR code: it no longer works, the phone holds the session token.
    Paired,
}

pub struct Rc {
    /// The one-time pairing token in the QR code (the session moves to a new one once paired).
    pub token: String,
    /// What the phone opens (also encoded in the QR code).
    pub link: String,
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<Out>,
    task: tokio::task::JoinHandle<()>,
}

struct Shared {
    backlog: Mutex<VecDeque<String>>,
    /// Phones that said hello and are still connected.
    phones: AtomicUsize,
    pending: Mutex<HashMap<u64, std::sync::mpsc::Sender<bool>>>,
    next_id: AtomicU64,
    on_cancel: Box<dyn Fn() + Send + Sync>,
    commands: mpsc::UnboundedSender<Command>,
    status: Mutex<String>,
    /// Tasks from the phone waiting for the agent to be free.
    queue: Mutex<VecDeque<String>>,
    queued: tokio::sync::Notify,
    /// `{"kind":"models",...}` as last set by the agent.
    models: Mutex<Option<Value>>,
    out: Mutex<Option<mpsc::UnboundedSender<Out>>>,
    /// The QR token was used: the session now runs on a token only the paired phone knows.
    paired: std::sync::atomic::AtomicBool,
}

impl Shared {
    fn broadcast(&self, v: &Value) {
        if let Some(out) = self.out.lock().unwrap().as_ref() {
            let _ = out.send(Out::Broadcast(v.to_string()));
        }
    }

    fn queue_state(&self) -> Value {
        json!({ "kind": "queue", "items": self.queue.lock().unwrap().iter().cloned().collect::<Vec<_>>() })
    }
}

enum Out {
    Broadcast(String),
}

/// Messages from WebRTC callbacks back into the session loop.
enum Internal {
    Answer(String, RTCSessionDescription, Arc<dyn PeerConnection>),
    Open(String, Arc<dyn DataChannel>),
    Text(String, String),
    Closed(String),
}

#[derive(Default)]
struct Phone {
    pc: Option<Arc<dyn PeerConnection>>,
    dc: Option<Arc<dyn DataChannel>>,
    hello: bool,
}

impl Rc {
    /// Joins the relay and returns the session plus the phone's commands (tasks come from
    /// [`Rc::next_task`]). `on_cancel` cancels the running task (the phone's Stop button).
    pub async fn start(relay: &str, stun: &[String], on_cancel: impl Fn() + Send + Sync + 'static) -> Result<(Rc, mpsc::UnboundedReceiver<Command>)> {
        let base = relay.trim_end_matches('/').to_string();
        if !base.starts_with("https://") && !base.starts_with("http://") {
            bail!("rc_relay must be an http(s) URL, e.g. https://rc.example.com");
        }
        let token = random_hex(20)?;
        let link = format!("{base}/#t={token}");
        let ws_url = format!("{}/ws", base.replacen("https://", "wss://", 1).replacen("http://", "ws://", 1));
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            backlog: Mutex::new(VecDeque::new()),
            phones: AtomicUsize::new(0),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            on_cancel: Box::new(on_cancel),
            commands: commands_tx,
            status: Mutex::new("connecting to the relay".into()),
            queue: Mutex::new(VecDeque::new()),
            queued: tokio::sync::Notify::new(),
            models: Mutex::new(None),
            out: Mutex::new(None),
            paired: std::sync::atomic::AtomicBool::new(false),
        });
        // fail fast if the relay is unreachable, then keep reconnecting in the background
        let first = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(&ws_url))
            .await
            .context("relay did not answer within 10 s")?
            .with_context(|| format!("cannot reach the relay at {ws_url}"))?
            .0;
        let (out, out_rx) = mpsc::unbounded_channel();
        *shared.out.lock().unwrap() = Some(out.clone());
        let stun: Vec<String> = if stun.is_empty() { DEFAULT_STUN.iter().map(|s| s.to_string()).collect() } else { stun.to_vec() };
        let task = tokio::spawn(session(ws_url, Some(first), token.clone(), stun, shared.clone(), out_rx));
        Ok((Rc { token, link, shared, out, task }, commands_rx))
    }

    /// The next queued task from the phone (waits until there is one).
    pub async fn next_task(&self) -> String {
        loop {
            let notified = self.shared.queued.notified();
            // take it out first: the queue's lock must be released before queue_state() locks it again
            let next = self.shared.queue.lock().unwrap().pop_front();
            if let Some(t) = next {
                self.shared.broadcast(&self.shared.queue_state());
                return t;
            }
            notified.await;
        }
    }

    /// Tasks waiting in the queue.
    pub fn queued(&self) -> usize {
        self.shared.queue.lock().unwrap().len()
    }

    /// The models the phone may pick from, and the current one.
    pub fn set_models(&self, items: &[String], current: &str) {
        let v = json!({ "kind": "models", "items": items, "current": current });
        *self.shared.models.lock().unwrap() = Some(v.clone());
        self.shared.broadcast(&v);
    }

    /// Sends a JSON value to every connected phone and keeps it for phones that connect later.
    pub fn publish(&self, v: &Value) {
        let s = v.to_string();
        let mut b = self.shared.backlog.lock().unwrap();
        b.push_back(s.clone());
        while b.len() > BACKLOG {
            b.pop_front();
        }
        drop(b);
        let _ = self.out.send(Out::Broadcast(s));
    }

    /// Sends without keeping it in the backlog (streamed text, spinners, approvals).
    pub fn publish_transient(&self, v: &Value) {
        let _ = self.out.send(Out::Broadcast(v.to_string()));
    }

    /// Phones connected right now.
    pub fn phones(&self) -> usize {
        self.shared.phones.load(Ordering::Relaxed)
    }

    /// True once a phone used the QR code (it no longer works).
    pub fn paired(&self) -> bool {
        self.shared.paired.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> String {
        self.shared.status.lock().unwrap().clone()
    }

    /// Asks the phones to approve something; blocks the calling thread until one answers or
    /// [`APPROVAL_TIMEOUT`] passes (`None`). Call it from a blocking context.
    pub fn ask(&self, mut request: Value) -> Option<bool> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        self.shared.pending.lock().unwrap().insert(id, tx);
        request["kind"] = json!("approval");
        request["id"] = json!(id);
        self.publish_transient(&request);
        let answer = rx.recv_timeout(APPROVAL_TIMEOUT).ok();
        self.shared.pending.lock().unwrap().remove(&id);
        // tell every phone the question is closed (answered elsewhere or timed out)
        self.publish_transient(&json!({ "kind": "approval_closed", "id": id, "ok": answer }));
        answer
    }

    /// Leaves the relay: the link stops working.
    pub fn stop(&self) {
        self.task.abort();
    }
}

async fn session(ws_url: String, mut first: Option<WsStream>, token: String, stun: Vec<String>, shared: Arc<Shared>, mut out_rx: mpsc::UnboundedReceiver<Out>) {
    let mut room = room_for(&token);
    let mut cipher = cipher_for(&token);
    let mut backoff = 1u64;
    loop {
        let ws = match first.take() {
            Some(ws) => ws,
            None => match tokio_tungstenite::connect_async(&ws_url).await {
                Ok((ws, _)) => ws,
                Err(e) => {
                    *shared.status.lock().unwrap() = format!("relay unreachable ({e}); retrying");
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(30);
                    continue;
                }
            },
        };
        backoff = 1;
        *shared.status.lock().unwrap() = "waiting for a phone".into();
        if let Some(session_token) = run_connection(ws, &room, &cipher, &stun, &shared, &mut out_rx).await {
            // paired: the QR room is left for good, the phone follows to the new one
            room = room_for(&session_token);
            cipher = cipher_for(&session_token);
            shared.phones.store(0, Ordering::Relaxed);
            *shared.status.lock().unwrap() = "paired; waiting for the phone to reconnect".into();
            continue;
        }
        shared.phones.store(0, Ordering::Relaxed);
        *shared.status.lock().unwrap() = "relay connection lost; reconnecting".into();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Serves one relay connection; `Some(token)` when a phone paired and the session moves to it.
async fn run_connection(
    ws: WsStream,
    room: &str,
    cipher: &Aes256Gcm,
    stun: &[String],
    shared: &Arc<Shared>,
    out_rx: &mut mpsc::UnboundedReceiver<Out>,
) -> Option<String> {
    let (mut sink, mut stream) = ws.split();
    if sink.send(Ws::Text(json!({ "t": "join", "room": room, "role": "agent" }).to_string().into())).await.is_err() {
        return None;
    }
    let mut rekeyed = None;
    let (int_tx, mut int_rx) = mpsc::unbounded_channel::<Internal>();
    let mut phones: HashMap<String, Phone> = HashMap::new();
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    loop {
        tokio::select! {
            m = stream.next() => {
                let Some(Ok(m)) = m else { break };
                let Ws::Text(t) = m else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                match v["t"].as_str() {
                    Some("peer") => {
                        if let Some(id) = v["id"].as_str() {
                            phones.insert(id.to_string(), Phone::default());
                        }
                    }
                    Some("left") => {
                        if let Some(p) = v["id"].as_str().and_then(|id| phones.remove(id)) {
                            close(p).await;
                            refresh_status(shared, &phones);
                        }
                    }
                    Some("msg") => {
                        let Some(from) = v["from"].as_str().map(str::to_string) else { continue };
                        let data = &v["data"];
                        match data["kind"].as_str() {
                            Some("offer") => {
                                let Ok(offer) = serde_json::from_value::<RTCSessionDescription>(data["sdp"].clone()) else { continue };
                                // gathering ICE candidates takes seconds: never block the loop on it
                                let (tx, stun, id) = (int_tx.clone(), stun.to_vec(), from.clone());
                                tokio::spawn(async move {
                                    if let Err(e) = answer(offer, &stun, id.clone(), tx.clone()).await {
                                        let _ = tx.send(Internal::Closed(format!("{id}: {e:#}")));
                                    }
                                });
                            }
                            Some("enc") => {
                                if let Some(text) = data["v"].as_str().and_then(|c| decrypt(cipher, c)) {
                                    rekeyed = app_message(&from, &text, shared, &mut phones, &mut sink, cipher).await;
                                    if rekeyed.is_some() { break }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some("error") => {
                        *shared.status.lock().unwrap() = format!("relay: {}", v["error"]);
                    }
                    _ => {}
                }
            }
            i = int_rx.recv() => {
                let Some(i) = i else { continue };
                match i {
                    Internal::Answer(id, sdp, pc) => {
                        // kept with the phone so it is closed when the phone leaves
                        if let Some(old) = phones.entry(id.clone()).or_default().pc.replace(pc) {
                            let _ = old.close().await;
                        }
                        let msg = json!({ "t": "send", "to": id, "data": { "kind": "answer", "sdp": sdp } });
                        if sink.send(Ws::Text(msg.to_string().into())).await.is_err() { break }
                    }
                    Internal::Open(id, dc) => {
                        if let Some(p) = phones.get_mut(&id) { p.dc = Some(dc); }
                        refresh_status(shared, &phones);
                    }
                    Internal::Text(id, text) => {
                        rekeyed = app_message(&id, &text, shared, &mut phones, &mut sink, cipher).await;
                        if rekeyed.is_some() { break }
                    }
                    Internal::Closed(id) => {
                        // P2P gone (or never came): keep talking through the relay
                        let id = id.split(':').next().unwrap_or("").to_string();
                        if let Some(p) = phones.get_mut(&id) { p.dc = None; }
                        refresh_status(shared, &phones);
                    }
                }
            }
            o = out_rx.recv() => {
                let Some(Out::Broadcast(s)) = o else { continue };
                let ids: Vec<String> = phones.iter().filter(|(_, p)| p.hello).map(|(id, _)| id.clone()).collect();
                for id in ids {
                    if send_to(&id, &s, &phones, &mut sink, cipher).await.is_err() { return None }
                }
            }
            _ = ping.tick() => {
                if sink.send(Ws::Ping(Vec::new().into())).await.is_err() { break }
            }
        }
    }
    for (_, p) in phones.drain() {
        close(p).await;
    }
    rekeyed
}

fn refresh_status(shared: &Shared, phones: &HashMap<String, Phone>) {
    let n = phones.values().filter(|p| p.hello).count();
    let p2p = phones.values().filter(|p| p.hello && p.dc.is_some()).count();
    shared.phones.store(n, Ordering::Relaxed);
    *shared.status.lock().unwrap() = match n {
        0 => "waiting for a phone".into(),
        _ => format!("{n} phone(s) connected: {p2p} direct (P2P), {} through the relay (encrypted)", n - p2p),
    };
}

/// Over the data channel when it is open, otherwise encrypted through the relay.
async fn send_to(id: &str, text: &str, phones: &HashMap<String, Phone>, sink: &mut Sink, cipher: &Aes256Gcm) -> Result<(), ()> {
    if let Some(dc) = phones.get(id).and_then(|p| p.dc.as_ref()) {
        if dc.send_text(text).await.is_ok() {
            return Ok(());
        }
    }
    let msg = json!({ "t": "send", "to": id, "data": { "kind": "enc", "v": encrypt(cipher, text) } });
    sink.send(Ws::Text(msg.to_string().into())).await.map_err(|_| ())
}

/// Handles one phone message; `Some(token)` when it paired a phone (see the module docs).
async fn app_message(from: &str, text: &str, shared: &Shared, phones: &mut HashMap<String, Phone>, sink: &mut Sink, cipher: &Aes256Gcm) -> Option<String> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return None };
    match v["type"].as_str() {
        Some("hello") if !shared.paired.load(Ordering::Relaxed) => {
            // first phone on the QR token: hand it a session token and leave the QR room
            let token = random_hex(20).ok()?;
            send_to(from, &json!({ "kind": "rekey", "t": token }).to_string(), phones, sink, cipher).await.ok()?;
            shared.paired.store(true, Ordering::Relaxed);
            let _ = shared.commands.send(Command::Paired);
            return Some(token);
        }
        Some("hello") => {
            phones.entry(from.to_string()).or_default().hello = true;
            refresh_status(shared, phones);
            let backlog: Vec<String> = shared.backlog.lock().unwrap().iter().cloned().collect();
            let _ = send_to(from, &json!({ "kind": "hello_ack", "events": backlog.len() }).to_string(), phones, sink, cipher).await;
            let models = shared.models.lock().unwrap().clone();
            let state = backlog.into_iter().chain(models.map(|m| m.to_string())).chain([shared.queue_state().to_string()]);
            for e in state {
                if send_to(from, &e, phones, sink, cipher).await.is_err() {
                    return None;
                }
            }
        }
        Some("task") => {
            if let Some(t) = v["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                shared.queue.lock().unwrap().push_back(t.to_string());
                shared.queued.notify_one();
                shared.broadcast(&shared.queue_state());
            }
        }
        Some("dequeue") => {
            let Some(i) = v["index"].as_u64() else { return None };
            let removed = {
                let mut q = shared.queue.lock().unwrap();
                (i as usize) < q.len() && q.remove(i as usize).is_some()
            };
            if removed {
                shared.broadcast(&shared.queue_state());
            }
        }
        Some("model") => {
            if let Some(n) = v["name"].as_str().filter(|n| !n.is_empty()) {
                let _ = shared.commands.send(Command::Model(n.to_string()));
            }
        }
        Some("cancel") => (shared.on_cancel)(),
        Some("approve") => {
            let (Some(id), Some(ok)) = (v["id"].as_u64(), v["ok"].as_bool()) else { return None };
            if let Some(tx) = shared.pending.lock().unwrap().remove(&id) {
                let _ = tx.send(ok);
            }
        }
        _ => {}
    }
    None
}

/// WebRTC side for one phone: the phone offers, the agent answers with all ICE candidates
/// gathered (no trickle: one round trip through the relay).
async fn answer(offer: RTCSessionDescription, stun: &[String], id: String, tx: mpsc::UnboundedSender<Internal>) -> Result<()> {
    let (gathered_tx, mut gathered_rx) = mpsc::unbounded_channel();
    let handler = Arc::new(Handler { id: id.clone(), tx: tx.clone(), gathered: gathered_tx });
    let config = RTCConfigurationBuilder::new().with_ice_servers(vec![RTCIceServer { urls: stun.to_vec(), ..Default::default() }]).build();
    let pc: Arc<dyn PeerConnection> = Arc::new(
        PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_media_engine(MediaEngine::default())
            .with_handler(handler)
            .with_udp_addrs(vec!["0.0.0.0:0"])
            .build()
            .await
            .context("create peer connection")?,
    );
    pc.set_remote_description(offer).await.context("set offer")?;
    let local = pc.create_answer(None).await.context("create answer")?;
    pc.set_local_description(local).await.context("set answer")?;
    // STUN can take a moment; send what is known after 5 s at most
    let _ = tokio::time::timeout(Duration::from_secs(5), gathered_rx.recv()).await;
    let desc = pc.local_description().await.context("no local description")?;
    let _ = tx.send(Internal::Answer(id, desc, pc));
    Ok(())
}

struct Handler {
    id: String,
    tx: mpsc::UnboundedSender<Internal>,
    gathered: mpsc::UnboundedSender<()>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathered.send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if matches!(state, RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed | RTCPeerConnectionState::Disconnected) {
            let _ = self.tx.send(Internal::Closed(self.id.clone()));
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let (id, tx) = (self.id.clone(), self.tx.clone());
        tokio::spawn(async move {
            while let Some(event) = dc.poll().await {
                match event {
                    DataChannelEvent::OnOpen => {
                        let _ = tx.send(Internal::Open(id.clone(), dc.clone()));
                    }
                    DataChannelEvent::OnMessage(m) => {
                        let _ = tx.send(Internal::Text(id.clone(), String::from_utf8_lossy(&m.data).into_owned()));
                    }
                    DataChannelEvent::OnClose => {
                        let _ = tx.send(Internal::Closed(id.clone()));
                        break;
                    }
                    _ => {}
                }
            }
        });
    }
}

async fn close(p: Phone) {
    if let Some(pc) = p.pc {
        let _ = pc.close().await;
    }
}

pub fn encrypt(cipher: &Aes256Gcm, text: &str) -> String {
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).expect("OS random numbers");
    let ct = cipher.encrypt(Nonce::from_slice(&nonce), text.as_bytes()).expect("AES-GCM encrypt");
    let mut buf = nonce.to_vec();
    buf.extend(ct);
    B64.encode(buf)
}

pub fn decrypt(cipher: &Aes256Gcm, b64: &str) -> Option<String> {
    let buf = B64.decode(b64).ok()?;
    if buf.len() < 12 + 16 {
        return None;
    }
    let pt = cipher.decrypt(Nonce::from_slice(&buf[..12]), &buf[12..]).ok()?;
    String::from_utf8(pt).ok()
}

/// The cipher both sides derive from the session token.
pub fn cipher_for(token: &str) -> Aes256Gcm {
    Aes256Gcm::new_from_slice(&Sha256::digest(format!("agent-rc-key:{token}").as_bytes())).expect("32-byte key")
}

/// The relay room for a token.
pub fn room_for(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no OS random numbers: {e}"))?;
    Ok(hex(&b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A self-contained HTML page with the link as a QR code, for the computer's browser.
pub fn qr_page(link: &str) -> Result<String> {
    let code = qrcode::QrCode::new(link.as_bytes()).context("QR code")?;
    let svg = code.render::<qrcode::render::svg::Color>().min_dimensions(320, 320).quiet_zone(true).build();
    Ok(format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>agent · remote control</title>
<style>body{{font-family:system-ui,sans-serif;background:#111;color:#eee;display:flex;flex-direction:column;align-items:center;gap:16px;padding:32px}}
.qr{{background:#fff;padding:16px;border-radius:16px}}code{{background:#222;padding:6px 10px;border-radius:8px;word-break:break-all;max-width:560px}}p{{color:#aaa;max-width:560px;text-align:center}}</style></head>
<body><h2>Scan with the phone</h2><div class="qr">{svg}</div><code>{link}</code>
<p>The link holds this session's key after <b>#</b>: anyone with it can control the agent until you run <b>/rc stop</b>. Close this page after scanning.</p></body></html>"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_round_trip_and_tamper_detection() {
        let c = cipher_for("tok");
        let e = encrypt(&c, "{\"type\":\"task\"}");
        assert_eq!(decrypt(&c, &e).as_deref(), Some("{\"type\":\"task\"}"));
        assert!(decrypt(&cipher_for("other"), &e).is_none(), "wrong token");
        let mut raw = B64.decode(&e).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        assert!(decrypt(&c, &B64.encode(raw)).is_none(), "tampered");
        assert_eq!(room_for("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    /// Agent <-> relay <-> a phone that never manages P2P: everything goes encrypted through
    /// the relay, which only ever sees ciphertext.
    #[tokio::test(flavor = "multi_thread")]
    async fn phone_controls_the_agent_through_the_relay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum_serve(listener).await });
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c = cancelled.clone();
        let (rc, mut commands) = Rc::start(&format!("http://{addr}"), &[], move || c.store(true, Ordering::Relaxed)).await.unwrap();
        assert!(rc.link.starts_with(&format!("http://{addr}/#t=")));
        rc.publish(&json!({ "kind": "start", "task": "earlier" }));

        let join = |token: &str| Ws::Text(json!({ "t": "join", "room": room_for(token), "role": "client" }).to_string().into());
        let (mut phone, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        phone.send(join(&rc.token)).await.unwrap();
        let qr_cipher = cipher_for(&rc.token);
        let qr_send =
            |v: Value| Ws::Text(json!({ "t": "send", "to": "agent", "data": { "kind": "enc", "v": encrypt(&qr_cipher, &v.to_string()) } }).to_string().into());
        async fn recv_app(phone: &mut WsStream, cipher: &Aes256Gcm) -> Value {
            loop {
                let m = tokio::time::timeout(Duration::from_secs(10), phone.next()).await.expect("in time").unwrap().unwrap();
                let Ws::Text(t) = m else { continue };
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["t"] == "msg" {
                    assert_eq!(v["data"]["kind"], "enc", "the relay must only carry ciphertext");
                    return serde_json::from_str(&decrypt(cipher, v["data"]["v"].as_str().unwrap()).unwrap()).unwrap();
                }
            }
        }
        // the agent learns about the phone before the hello arrives
        tokio::time::sleep(Duration::from_millis(300)).await;
        // pairing: the QR token's first hello gets a session token, then the QR code is dead
        phone.send(qr_send(json!({ "type": "hello" }))).await.unwrap();
        let rekey = recv_app(&mut phone, &qr_cipher).await;
        assert_eq!(rekey["kind"], "rekey");
        let session = rekey["t"].as_str().unwrap().to_string();
        assert_ne!(session, rc.token);
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap(), Command::Paired);
        assert!(rc.paired());
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (mut stranger, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        stranger.send(join(&rc.token)).await.unwrap();
        loop {
            let Ws::Text(t) = stranger.next().await.unwrap().unwrap() else { continue };
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["t"] == "agent" {
                assert_eq!(v["online"], false, "the QR code no longer reaches the agent");
                break;
            }
        }
        let (mut phone, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        phone.send(join(&session)).await.unwrap();
        let cipher = cipher_for(&session);
        let send =
            |v: Value| Ws::Text(json!({ "t": "send", "to": "agent", "data": { "kind": "enc", "v": encrypt(&cipher, &v.to_string()) } }).to_string().into());
        tokio::time::sleep(Duration::from_millis(300)).await;
        phone.send(send(json!({ "type": "hello" }))).await.unwrap();
        assert_eq!(recv_app(&mut phone, &cipher).await["kind"], "hello_ack");
        assert_eq!(recv_app(&mut phone, &cipher).await["task"], "earlier", "backlog replayed");
        assert_eq!(recv_app(&mut phone, &cipher).await, json!({ "kind": "queue", "items": [] }), "queue state after the backlog");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(rc.phones(), 1);

        rc.publish(&json!({ "kind": "done", "summary": "ok" }));
        assert_eq!(recv_app(&mut phone, &cipher).await["summary"], "ok");

        rc.set_models(&["a.gguf".into(), "b.gguf".into()], "a.gguf");
        assert_eq!(recv_app(&mut phone, &cipher).await["current"], "a.gguf");
        phone.send(send(json!({ "type": "task", "text": "fix the bug" }))).await.unwrap();
        phone.send(send(json!({ "type": "task", "text": "then this" }))).await.unwrap();
        phone.send(send(json!({ "type": "task", "text": "drop me" }))).await.unwrap();
        // three queue updates; the last lists all three
        let mut q = json!(null);
        for _ in 0..3 {
            q = recv_app(&mut phone, &cipher).await;
        }
        assert_eq!(q["items"], json!(["fix the bug", "then this", "drop me"]));
        phone.send(send(json!({ "type": "dequeue", "index": 2 }))).await.unwrap();
        assert_eq!(recv_app(&mut phone, &cipher).await["items"], json!(["fix the bug", "then this"]));
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), rc.next_task()).await.unwrap(), "fix the bug");
        assert_eq!(recv_app(&mut phone, &cipher).await["items"], json!(["then this"]));
        assert_eq!(rc.queued(), 1);
        phone.send(send(json!({ "type": "model", "name": "b.gguf" }))).await.unwrap();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap(), Command::Model("b.gguf".into()));
        phone.send(send(json!({ "type": "cancel" }))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(cancelled.load(Ordering::Relaxed));

        let rc = Arc::new(rc);
        let r2 = rc.clone();
        let asked = tokio::task::spawn_blocking(move || r2.ask(json!({ "what": "run", "command": "rm -rf x" })));
        let req = recv_app(&mut phone, &cipher).await;
        assert_eq!((req["kind"].as_str(), req["command"].as_str()), (Some("approval"), Some("rm -rf x")));
        phone.send(send(json!({ "type": "approve", "id": req["id"], "ok": false }))).await.unwrap();
        assert_eq!(asked.await.unwrap(), Some(false));
    }

    async fn axum_serve(listener: tokio::net::TcpListener) {
        // the relay crate serves with axum; reuse its router
        agent_relay::serve(listener).await;
    }

    #[test]
    fn qr_page_embeds_the_link() {
        let p = qr_page("https://rc.example.com/#t=00ff").unwrap();
        assert!(p.contains("<svg") && p.contains("https://rc.example.com/#t=00ff"));
        assert_eq!(random_hex(20).unwrap().len(), 40);
    }
}
