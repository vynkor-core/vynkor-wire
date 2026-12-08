//! `wire-conformance` — a scripted fake kernel that checks how an SDK's
//! plugin behaves on the wire (FOUNDATION FND-04).
//!
//! ```text
//! wire-conformance [--only NAME]... [--list] -- <plugin command> [args...]
//! ```
//!
//! For every scenario the plugin command is started afresh with
//! `VYN_SOCKET_PATH` pointing at a socket this binary listens on. The
//! plugin must follow the contract in `docs/CONFORMANCE.md` (plugin id
//! `conformance-echo`, actions `echo`, `slow`, `event_count` and the
//! `conformance` confirmation gate). Exit status: 0 when every selected
//! scenario passed, 1 otherwise, 2 on a usage error.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use prost::Message;
use tokio::io::AsyncWriteExt;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixListener;
use tokio::process::{Child, Command};

use vynkor_wire::framing::{
    parse_frag_header, read_frame, serialize_header, write_frame, write_frame_raw, Frame,
    FLAG_FRAGMENTED, FLAG_MAC_PRESENT, FRAG_HEADER_SIZE, MAX_PAYLOAD_SIZE,
};
use vynkor_wire::mac::{compute_tag, derive_session_key, verify_tag, SESSION_NONCE_LEN};
use vynkor_wire::proto::vynkor::{
    envelope::Payload, ActionRequest, ActionStatus, Envelope, Event, PluginRegisterAck,
    PluginShutdown,
};

const PLUGIN_ID: &str = "conformance-echo";
const TICK_EVENT: &str = "conformance.tick";
const GATE_OP: &str = "conformance";
const CONFIRMER: &str = "conformance-confirmer";
const REQUIRED_ACTIONS: &[&str] = &[
    "echo",
    "slow",
    "event_count",
    "request_conformance",
    "confirm_conformance",
];
const SECRET: &str = "wire-conformance-secret";

type R<T> = Result<T, String>;

struct Scenario {
    name: &'static str,
    about: &'static str,
    /// The plugin gets `VYN_JWT_SECRET` and the ack a session nonce.
    mac: bool,
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "register",
        about: "registers as conformance-echo with protocol 1.x and the contract's actions",
        mac: false,
    },
    Scenario {
        name: "burst",
        about: "1000 echo requests sent back to back are all answered with their own params",
        mac: false,
    },
    Scenario {
        name: "disconnect",
        about: "the kernel closing the socket mid-request makes the plugin exit non-zero within 2 s",
        mac: false,
    },
    Scenario {
        name: "shutdown",
        about: "PluginShutdown makes the plugin exit 0 within 3 s",
        mac: false,
    },
    Scenario {
        name: "large",
        about: "a 900 KiB request arriving as slow fragments, and one compressed, are echoed intact",
        mac: false,
    },
    Scenario {
        name: "events",
        about: "500 events interleaved with 500 requests: every request answered, every event counted",
        mac: false,
    },
    Scenario {
        name: "slow-handler",
        about: "a slow action does not hold up echo requests sent after it",
        mac: false,
    },
    Scenario {
        name: "confirmation",
        about: "request_/confirm_ gate: outsiders get \"permission denied\", the confirmer executes once",
        mac: false,
    },
    Scenario {
        name: "mac",
        about: "with VYN_JWT_SECRET, every frame both ways carries a valid session MAC",
        mac: true,
    },
];

/// Kernel → plugin half. Cloned into a task for bursts: the plugin answers
/// while requests are still being written, so reading and writing must not
/// wait on each other (a real kernel does both at once).
#[derive(Clone)]
struct Writer(Arc<tokio::sync::Mutex<WriterInner>>);

struct WriterInner {
    half: OwnedWriteHalf,
    key: Option<[u8; 32]>,
    next_id: u64,
}

impl Writer {
    async fn send(&self, payload: Payload) -> R<()> {
        let mut w = self.0.lock().await;
        let env = Envelope {
            message_id: format!("k-{}", w.next_id),
            timestamp: now_ms(),
            sender_id: "kernel".into(),
            payload: Some(payload),
        };
        w.next_id += 1;
        let bytes = env.encode_to_vec();
        let mut frame = Frame {
            magic: 0x5652,
            flags: 0,
            length: bytes.len() as u32,
            target: target(PLUGIN_ID),
            crc32: crc32fast::hash(&bytes),
            payload: Arc::from(bytes.as_slice()),
            mac: None,
        };
        if let Some(key) = &w.key {
            frame.flags |= FLAG_MAC_PRESENT;
            frame.mac = Some(compute_tag(key, &serialize_header(&frame), &bytes));
        }
        write_frame_raw(&mut w.half, &frame)
            .await
            .map_err(|e| format!("write: {e}"))
    }

    async fn request(&self, id: &str, action: &str, params: &[u8], caller: &str) -> R<()> {
        self.send(Payload::ActionRequest(ActionRequest {
            action_id: id.into(),
            action: action.into(),
            params_json: params.to_vec(),
            timeout_ms: 30_000,
            caller_plugin_id: caller.into(),
            ..Default::default()
        }))
        .await
    }

    async fn next_id(&self) -> u64 {
        let mut w = self.0.lock().await;
        w.next_id += 1;
        w.next_id
    }
}

/// One plugin connection, seen from the kernel side.
struct Conn {
    read: OwnedReadHalf,
    w: Writer,
    key: Option<[u8; 32]>,
    /// stream_id → (total, fragments)
    partial: HashMap<u32, (u16, HashMap<u16, Vec<u8>>)>,
}

impl Conn {
    async fn send(&mut self, payload: Payload) -> R<()> {
        self.w.send(payload).await
    }

    async fn set_key(&mut self, key: [u8; 32]) {
        self.key = Some(key);
        self.w.0.lock().await.key = Some(key);
    }

    /// Spawn `n` requests on the writer while the caller keeps reading.
    fn spawn_requests(
        &self,
        reqs: Vec<(String, &'static str, Vec<u8>)>,
        events: bool,
    ) -> tokio::task::JoinHandle<R<()>> {
        let w = self.w.clone();
        tokio::spawn(async move {
            for (i, (id, action, params)) in reqs.into_iter().enumerate() {
                if events {
                    w.send(Payload::Event(Event {
                        event_id: format!("e{i}"),
                        event_type: TICK_EVENT.into(),
                        payload_json: format!("{{\"n\":{i}}}").into_bytes(),
                        retry_count: 0,
                        ..Default::default()
                    }))
                    .await?;
                }
                w.request(&id, action, &params, "caller").await?;
            }
            Ok(())
        })
    }

    /// Next envelope from the plugin; reassembles fragments and checks the
    /// MAC when a session key is set.
    async fn recv(&mut self, within: Duration) -> R<Envelope> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = tokio::time::timeout(left, read_frame(&mut self.read))
                .await
                .map_err(|_| format!("no frame from the plugin within {within:?}"))?
                .map_err(|e| format!("read: {e}"))?;
            if let Some(key) = &self.key {
                let tag = frame
                    .mac
                    .ok_or("frame without a MAC on a MAC session (FLAG_MAC_PRESENT unset)")?;
                if !verify_tag(key, &serialize_header(&frame), &frame.payload, &tag) {
                    return Err("frame MAC does not verify".into());
                }
            }
            let payload = if frame.flags & FLAG_FRAGMENTED != 0 {
                let h = parse_frag_header(&frame.payload).ok_or("short fragment header")?;
                let entry = self
                    .partial
                    .entry(h.stream_id)
                    .or_insert_with(|| (h.total, HashMap::new()));
                if entry.0 != h.total {
                    return Err("fragment total changed within a stream".into());
                }
                entry
                    .1
                    .insert(h.sequence, frame.payload[FRAG_HEADER_SIZE..].to_vec());
                if entry.1.len() < h.total as usize {
                    continue;
                }
                let (total, mut parts) = self.partial.remove(&h.stream_id).unwrap();
                let mut whole = Vec::new();
                for seq in 0..total {
                    whole.extend(parts.remove(&seq).ok_or("fragment missing")?);
                }
                whole
            } else {
                frame.payload.to_vec()
            };
            return Envelope::decode(payload.as_slice())
                .map_err(|e| format!("plugin sent a frame that is not an Envelope: {e}"));
        }
    }

    async fn request(&mut self, id: &str, action: &str, params: &[u8], caller: &str) -> R<()> {
        self.w.request(id, action, params, caller).await
    }

    /// Wait for the ActionResponse to `id`, skipping pings, acks and other
    /// housekeeping the SDK may send meanwhile.
    async fn response(&mut self, id: &str, within: Duration) -> R<(i32, Vec<u8>, String)> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("no response to {id} within {within:?}"));
            }
            if let Some(Payload::ActionResponse(r)) = self.recv(left).await?.payload {
                if r.action_id == id {
                    return Ok((r.status, r.data_json, r.error));
                }
                return Err(format!(
                    "expected a response to {id}, got one to {}",
                    r.action_id
                ));
            }
        }
    }

    async fn call(
        &mut self,
        action: &str,
        params: &[u8],
        caller: &str,
    ) -> R<(i32, Vec<u8>, String)> {
        let id = format!("{action}-{}", self.w.next_id().await);
        self.request(&id, action, params, caller).await?;
        self.response(&id, Duration::from_secs(10)).await
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn target(s: &str) -> [u8; 32] {
    let mut t = [0u8; 32];
    let b = s.as_bytes();
    t[..b.len().min(32)].copy_from_slice(&b[..b.len().min(32)]);
    t
}

fn nonce() -> [u8; SESSION_NONCE_LEN] {
    let mut n = [0u8; SESSION_NONCE_LEN];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut n))
        .is_err()
    {
        n[..8].copy_from_slice(&now_ms().to_be_bytes());
    }
    n
}

fn ok(status: i32) -> bool {
    status == ActionStatus::ActionOk as i32
}

fn json(bytes: &[u8]) -> R<serde_json::Value> {
    serde_json::from_slice(bytes).map_err(|e| format!("response is not JSON: {e}"))
}

/// Start the plugin, accept its connection and complete registration.
async fn start(cmd: &[String], dir: &Path, mac: bool) -> R<(Child, Conn)> {
    let sock = dir.join("kernel.sock");
    let listener =
        UnixListener::bind(&sock).map_err(|e| format!("bind {}: {e}", sock.display()))?;
    let mut command = Command::new(&cmd[0]);
    command
        .args(&cmd[1..])
        .env("VYN_SOCKET_PATH", &sock)
        .env_remove("VYN_JWT_SECRET")
        .env_remove("VYN_JWT_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            std::fs::File::create(dir.join("plugin.log")).map_err(|e| e.to_string())?,
        ))
        .stderr(Stdio::from(
            std::fs::OpenOptions::new()
                .append(true)
                .open(dir.join("plugin.log"))
                .map_err(|e| e.to_string())?,
        ))
        .kill_on_drop(true);
    if mac {
        command.env("VYN_JWT_SECRET", SECRET);
    }
    let child = command
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", cmd[0]))?;
    let (stream, _) = tokio::time::timeout(Duration::from_secs(20), listener.accept())
        .await
        .map_err(|_| "the plugin did not connect within 20 s".to_string())?
        .map_err(|e| format!("accept: {e}"))?;
    let (read, half) = stream.into_split();
    let mut conn = Conn {
        read,
        w: Writer(Arc::new(tokio::sync::Mutex::new(WriterInner {
            half,
            key: None,
            next_id: 0,
        }))),
        key: None,
        partial: HashMap::new(),
    };
    let reg = match conn.recv(Duration::from_secs(10)).await?.payload {
        Some(Payload::PluginRegister(r)) => r,
        other => return Err(format!("first message is not PluginRegister: {other:?}")),
    };
    if reg.plugin_id != PLUGIN_ID {
        return Err(format!(
            "plugin_id is {:?}, want {PLUGIN_ID:?}",
            reg.plugin_id
        ));
    }
    if !reg.protocol_version.starts_with("1.") {
        return Err(format!(
            "protocol_version {:?}: want 1.x",
            reg.protocol_version
        ));
    }
    let actions: HashSet<&str> = reg
        .manifest
        .as_ref()
        .map(|m| m.actions.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let missing: Vec<&&str> = REQUIRED_ACTIONS
        .iter()
        .filter(|a| !actions.contains(**a))
        .collect();
    if !missing.is_empty() {
        return Err(format!("manifest lacks actions {missing:?}"));
    }
    let n = nonce();
    conn.send(Payload::PluginRegisterAck(PluginRegisterAck {
        accepted: true,
        session_nonce: if mac { n.to_vec() } else { Vec::new() },
        ..Default::default()
    }))
    .await?;
    if mac {
        conn.set_key(derive_session_key(SECRET.as_bytes(), &n, PLUGIN_ID))
            .await;
    }
    Ok((child, conn))
}

/// Wait for the plugin's Subscribe to the tick event (sent from on_init).
async fn await_subscribe(conn: &mut Conn) -> R<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("no Subscribe to {TICK_EVENT} within 5 s"));
        }
        if let Some(Payload::Subscribe(s)) = conn.recv(left).await?.payload {
            if s.event_types.iter().any(|t| t == TICK_EVENT || t == "*") {
                return Ok(());
            }
        }
    }
}

async fn exit_within(child: &mut Child, within: Duration) -> R<std::process::ExitStatus> {
    tokio::time::timeout(within, child.wait())
        .await
        .map_err(|_| format!("the plugin was still running {within:?} later"))?
        .map_err(|e| format!("wait: {e}"))
}

async fn run(name: &str, cmd: &[String], dir: &Path, mac: bool) -> R<()> {
    let (mut child, mut conn) = start(cmd, dir, mac).await?;
    match name {
        "register" => {}
        "burst" | "mac" => {
            let n = if name == "mac" { 100 } else { 1000 };
            let reqs = (0..n)
                .map(|i| {
                    (
                        format!("b{i}"),
                        "echo",
                        format!("{{\"i\":{i}}}").into_bytes(),
                    )
                })
                .collect();
            let writer = conn.spawn_requests(reqs, false);
            let mut seen = HashSet::new();
            while seen.len() < n {
                let env = conn.recv(Duration::from_secs(20)).await?;
                if let Some(Payload::ActionResponse(r)) = env.payload {
                    let i: usize = r
                        .action_id
                        .strip_prefix('b')
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| format!("unknown action_id {}", r.action_id))?;
                    if !ok(r.status) {
                        return Err(format!("b{i}: status {} ({})", r.status, r.error));
                    }
                    if json(&r.data_json)? != serde_json::json!({ "i": i }) {
                        return Err(format!("b{i}: echoed the wrong params"));
                    }
                    if !seen.insert(i) {
                        return Err(format!("b{i} answered twice"));
                    }
                }
            }
            writer.await.map_err(|e| e.to_string())??;
        }
        "disconnect" => {
            conn.request("d1", "slow", br#"{"ms":10000}"#, "caller")
                .await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
            drop(conn);
            let status = exit_within(&mut child, Duration::from_secs(2)).await?;
            if status.success() {
                return Err("the plugin exited 0 after losing the kernel (the supervisor would not restart it)".into());
            }
            return Ok(());
        }
        "shutdown" => {
            conn.send(Payload::PluginShutdown(PluginShutdown {
                reason: "conformance".into(),
                grace_seconds: 2,
            }))
            .await?;
            let status = exit_within(&mut child, Duration::from_secs(3)).await?;
            if !status.success() {
                return Err(format!("requested shutdown exited with {status}"));
            }
            return Ok(());
        }
        "large" => {
            let blob: String = (0..900 * 1024)
                .map(|i| (b'a' + (i % 26) as u8) as char)
                .collect();
            let params = serde_json::to_vec(&serde_json::json!({ "blob": blob })).unwrap();
            // fragmented, 32 KiB chunks, 5 ms apart
            let env = Envelope {
                message_id: "k-large".into(),
                timestamp: now_ms(),
                sender_id: "kernel".into(),
                payload: Some(Payload::ActionRequest(ActionRequest {
                    action_id: "l1".into(),
                    action: "echo".into(),
                    params_json: params.clone(),
                    timeout_ms: 30_000,
                    caller_plugin_id: "caller".into(),
                    ..Default::default()
                })),
            };
            let bytes = env.encode_to_vec();
            assert!(bytes.len() <= MAX_PAYLOAD_SIZE);
            let chunks: Vec<&[u8]> = bytes.chunks(32 * 1024).collect();
            for (seq, chunk) in chunks.iter().enumerate() {
                let mut p = Vec::with_capacity(FRAG_HEADER_SIZE + chunk.len());
                p.extend_from_slice(&7u16.to_be_bytes());
                p.extend_from_slice(&(seq as u16).to_be_bytes());
                p.extend_from_slice(&(chunks.len() as u16).to_be_bytes());
                p.extend_from_slice(&42u32.to_be_bytes());
                p.extend_from_slice(chunk);
                let mut w = conn.w.0.lock().await;
                write_frame(&mut w.half, PLUGIN_ID, FLAG_FRAGMENTED, &p)
                    .await
                    .map_err(|e| format!("write fragment: {e}"))?;
                w.half.flush().await.map_err(|e| e.to_string())?;
                drop(w);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let (status, data, err) = conn.response("l1", Duration::from_secs(20)).await?;
            if !ok(status) || data != params {
                return Err(format!(
                    "fragmented request: status {status} ({err}), {} bytes back",
                    data.len()
                ));
            }
            // one frame, compressed by write_frame_raw (≥ 64 KiB)
            conn.request("l2", "echo", &params, "caller").await?;
            let (status, data, err) = conn.response("l2", Duration::from_secs(20)).await?;
            if !ok(status) || data != params {
                return Err(format!(
                    "compressed request: status {status} ({err}), {} bytes back",
                    data.len()
                ));
            }
        }
        "events" => {
            await_subscribe(&mut conn).await?;
            let reqs = (0..500)
                .map(|i| (format!("q{i}"), "echo", b"{}".to_vec()))
                .collect();
            let writer = conn.spawn_requests(reqs, true);
            let mut answered = HashSet::new();
            while answered.len() < 500 {
                if let Some(Payload::ActionResponse(r)) =
                    conn.recv(Duration::from_secs(20)).await?.payload
                {
                    if !ok(r.status) {
                        return Err(format!(
                            "{}: status {} ({})",
                            r.action_id, r.status, r.error
                        ));
                    }
                    answered.insert(r.action_id);
                }
            }
            writer.await.map_err(|e| e.to_string())??;
            // events are handled concurrently; give the last ones a moment
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let (status, data, err) = conn.call("event_count", b"{}", "caller").await?;
                if !ok(status) {
                    return Err(format!("event_count: status {status} ({err})"));
                }
                let n = json(&data)?["count"].as_u64().unwrap_or(u64::MAX);
                if n == 500 {
                    break;
                }
                if n > 500 || Instant::now() > deadline {
                    return Err(format!("event_count is {n}, want 500"));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        "slow-handler" => {
            conn.request("s1", "slow", br#"{"ms":1500}"#, "caller")
                .await?;
            let started = Instant::now();
            for i in 0..20 {
                conn.request(&format!("f{i}"), "echo", b"{}", "caller")
                    .await?;
            }
            let mut fast = 0;
            loop {
                let env = conn.recv(Duration::from_secs(10)).await?;
                let Some(Payload::ActionResponse(r)) = env.payload else {
                    continue;
                };
                if r.action_id == "s1" {
                    if fast < 20 {
                        return Err(format!(
                            "slow answered before {} of the 20 echoes: the handler blocks the loop",
                            20 - fast
                        ));
                    }
                    if json(&r.data_json)? != serde_json::json!({ "slept": 1500 }) {
                        return Err("slow returned the wrong data".into());
                    }
                    break;
                }
                fast += 1;
                if fast == 20 && started.elapsed() >= Duration::from_millis(1500) {
                    return Err("echoes waited for the slow action".into());
                }
            }
        }
        "confirmation" => {
            let params = br#"{"amount":7}"#;
            let (status, data, err) = conn
                .call(&format!("request_{GATE_OP}"), params, "conformance-caller")
                .await?;
            if !ok(status) {
                return Err(format!("request_{GATE_OP}: status {status} ({err})"));
            }
            let pending = json(&data)?["pending_id"]
                .as_str()
                .ok_or("request_ response lacks pending_id")?
                .to_string();
            let confirm =
                serde_json::to_vec(&serde_json::json!({ "pending_id": pending })).unwrap();
            // every SDK answers ACTION_ERROR with "permission denied: …"
            let (status, _, err) = conn
                .call(&format!("confirm_{GATE_OP}"), &confirm, "intruder")
                .await?;
            if ok(status) || !err.contains("permission denied") {
                return Err(format!("confirm from an outsider: status {status} ({err}), want an error saying \"permission denied\""));
            }
            let (status, data, err) = conn
                .call(&format!("confirm_{GATE_OP}"), &confirm, CONFIRMER)
                .await?;
            if !ok(status) {
                return Err(format!("confirm from {CONFIRMER}: status {status} ({err}) — an outsider's attempt must not consume the pending request"));
            }
            if json(&data)? != serde_json::json!({ "amount": 7 }) {
                return Err("confirm did not execute the stored params".into());
            }
            let (status, _, _) = conn
                .call(&format!("confirm_{GATE_OP}"), &confirm, CONFIRMER)
                .await?;
            if ok(status) {
                return Err("a pending request was executed twice".into());
            }
        }
        other => return Err(format!("unknown scenario {other}")),
    }
    // every scenario that keeps the plugin alive also checks it is still healthy
    let (status, data, err) = conn.call("echo", br#"{"still":"alive"}"#, "caller").await?;
    if !ok(status) || json(&data)? != serde_json::json!({ "still": "alive" }) {
        return Err(format!("final echo: status {status} ({err})"));
    }
    let _ = child.start_kill();
    Ok(())
}

fn usage() -> ! {
    eprintln!("usage: wire-conformance [--only NAME]... [--list] -- <plugin command> [args...]");
    std::process::exit(2)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut only: Vec<String> = Vec::new();
    let mut cmd: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--list" => {
                for s in SCENARIOS {
                    println!("{:<14} {}", s.name, s.about);
                }
                return;
            }
            "--only" => only.push(it.next().unwrap_or_else(|| usage())),
            "--" => {
                cmd = it.by_ref().collect();
                break;
            }
            _ => usage(),
        }
    }
    if cmd.is_empty() {
        usage();
    }
    for o in &only {
        if !SCENARIOS.iter().any(|s| s.name == o) {
            eprintln!("unknown scenario {o}; --list shows them");
            std::process::exit(2);
        }
    }
    let base: PathBuf =
        std::env::temp_dir().join(format!("wire-conformance-{}", std::process::id()));
    let mut failed = 0;
    let mut ran = 0;
    for s in SCENARIOS {
        if !only.is_empty() && !only.iter().any(|o| o == s.name) {
            continue;
        }
        ran += 1;
        let dir = base.join(s.name);
        let _ = std::fs::create_dir_all(&dir);
        let t = Instant::now();
        let r = tokio::time::timeout(Duration::from_secs(90), run(s.name, &cmd, &dir, s.mac))
            .await
            .unwrap_or_else(|_| Err("scenario took longer than 90 s".into()));
        match r {
            Ok(()) => println!("PASS {:<14} {:>6} ms", s.name, t.elapsed().as_millis()),
            Err(e) => {
                failed += 1;
                println!("FAIL {:<14} {e}", s.name);
                if let Ok(log) = std::fs::read_to_string(dir.join("plugin.log")) {
                    for line in log
                        .lines()
                        .rev()
                        .take(5)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                    {
                        println!("     | {line}");
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&base);
    println!("{} passed, {failed} failed", ran - failed);
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
