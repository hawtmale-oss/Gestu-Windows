//! S8b: phone pairing + approve/view API (desktop side).
//!
//! Threat model (v1, honest): a loopback-era debug bridge is NOT
//! reused here because phones are on the LAN, not loopback. Instead:
//! - The listener binds `0.0.0.0` ONLY after the user presses
//!   "Pair phone" in Settings. If the pairing window expires
//!   unpaired, a closer task aborts the listener (S23); after a
//!   successful pairing the listener stays up to serve the paired
//!   device's authenticated requests, until app exit or restart.
//! - Pairing requires a fresh 6-digit code shown on the desktop,
//!   valid 3 minutes, 5 attempts max, one successful use.
//! - After pairing, every request needs `Authorization: Bearer
//!   <token>` where the token is 32 random bytes; only its SHA-256
//!   hash is stored (settings `paired_devices`). Revoke anytime in
//!   Settings (removing the row kills the token immediately).
//! - All operations go through the same `DebugBridge` surface as the
//!   loopback CLI, so phone and CLI have identical semantics
//!   (presets + gates included). No separate privileged path.
//! - Every window gets an in-memory TLS key. Compare its certificate
//!   fingerprint on both screens before sending the six-digit code.
//!   No HTTP fallback. The same certificate serves subsequent requests.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gestu_storage::settings::AppSettings;
use gestu_win::debug_server::DebugBridge;
use rand::Rng;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::AbortHandle;
use tokio_rustls::{TlsAcceptor, rustls};

pub const MOBILE_PORT_FILENAME: &str = "mobile.port";
pub const PAIR_WINDOW_SECS: u64 = 180;
pub const PAIR_MAX_ATTEMPTS: u8 = 5;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_HEADER_LINES: usize = 64;

#[derive(Debug, Clone)]
pub struct PairWindow {
    pub code: String,
    pub expires: Instant,
    pub attempts: u8,
}

#[derive(Debug, PartialEq)]
pub enum PairOutcome {
    Success,
    Wrong { remaining: u8 },
    Closed,
}

/// One pairing attempt against an open window. Wrong codes burn an
/// attempt; reaching the cap (or expiry) closes the window.
pub fn pair_attempt(window: &mut PairWindow, entered: &str, now: Instant) -> PairOutcome {
    if now >= window.expires || window.attempts >= PAIR_MAX_ATTEMPTS {
        return PairOutcome::Closed;
    }
    if gestu_win::single_instance::constant_time_eq(entered.as_bytes(), window.code.as_bytes()) {
        return PairOutcome::Success;
    }
    window.attempts += 1;
    if window.attempts >= PAIR_MAX_ATTEMPTS {
        PairOutcome::Closed
    } else {
        PairOutcome::Wrong {
            remaining: PAIR_MAX_ATTEMPTS - window.attempts,
        }
    }
}

pub fn gen_code() -> String {
    let mut bytes = [0u8; 4];
    rand::rng().fill_bytes(&mut bytes);
    format!("{:06}", u32::from_be_bytes(bytes) % 1_000_000)
}

pub fn gen_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// S23: has a paired-device token expired? `None` (devices paired
/// before token expiry existed, decoded from old JSON) never
/// expires; `Some(t)` expires at `t` inclusive (`now >= t`).
pub fn token_expired(expires_at: Option<i64>, now_ms: i64) -> bool {
    matches!(expires_at, Some(t) if now_ms >= t)
}

/// S23: should the closer task shut the listener down? True iff a
/// window is currently stored, it is still the *same* window the
/// closer was spawned for (same code + expiry pair — a re-pairing
/// installs a new window and must not be aborted by the old
/// closer), and that window has expired.
///
/// Signature fits the existing [`PairWindow`], whose expiry is an
/// [`Instant`] (monotonic, for the in-memory window) rather than an
/// epoch-ms timestamp (used only for the persisted device token,
/// see [`token_expired`]).
pub fn should_close_listener(
    current: Option<&PairWindow>,
    captured_code: &str,
    captured_expires: Instant,
    now: Instant,
) -> bool {
    let Some(window) = current else {
        return false;
    };
    window.code == captured_code && window.expires == captured_expires && now >= window.expires
}

/// Best-effort LAN IP of the primary outbound interface.
pub fn lan_ip() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

/// Controller-held pairing state: current window + listener abort.
#[derive(Default)]
pub struct MobilePairing {
    window: AsyncMutex<Option<PairWindow>>,
    abort: AsyncMutex<Option<AbortHandle>>,
}

struct ServerState {
    bridge: Arc<dyn DebugBridge>,
    settings: AppSettings,
    pairing: Arc<MobilePairing>,
    window_expires: Instant,
}

pub struct LanOffer {
    pub address: String,
    pub code: String,
    pub fingerprint: String,
}

// The displayed 128-bit prefix is for visual comparison. The phone
// saves the full certificate and validates the IP subjectAltName.
fn fingerprint(cert: &CertificateDer<'_>) -> String {
    Sha256::digest(cert.as_ref())[..16]
        .chunks_exact(2)
        .map(hex::encode_upper)
        .collect::<Vec<_>>()
        .join(" ")
}

fn lan_tls(ip: &str) -> Result<(TlsAcceptor, CertificateDer<'static>), String> {
    let identity = rcgen::generate_simple_self_signed(vec![ip.to_owned()])
        .map_err(|e| format!("Couldn't create a pairing certificate: {e}"))?;
    let cert = identity.cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_no_client_auth()
    .with_single_cert(vec![cert.clone()], key.into())
    .map_err(|e| e.to_string())?;
    Ok((TlsAcceptor::from(Arc::new(config)), cert))
}

/// Start (or restart) pairing: bind 0.0.0.0 ephemeral, mint a code,
/// write `mobile.port`, spawn the accept loop on the controller
/// runtime. The certificate is scoped to the displayed IP and listener.
pub fn start_pairing(
    ctrl: &Arc<crate::state::AppController>,
    bridge: Arc<dyn DebugBridge>,
    data_dir: &Path,
) -> Result<LanOffer, String> {
    let pairing = ctrl.mobile_pairing.clone();
    let settings = ctrl.settings.clone();
    let data_dir = data_dir.to_path_buf();
    ctrl.runtime.block_on(async move {
        let ip = lan_ip().ok_or("Connect this PC to your local network and try again.")?;
        let (tls, cert) = lan_tls(&ip)?;
        let listener = TcpListener::bind("0.0.0.0:0")
            .await
            .map_err(|e| format!("Couldn't start phone pairing: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Couldn't start phone pairing: {e}"))?
            .port();
        let code = gen_code();
        let expires = Instant::now() + Duration::from_secs(PAIR_WINDOW_SECS);
        {
            let mut w = pairing.window.lock().await;
            *w = Some(PairWindow {
                code: code.clone(),
                expires,
                attempts: 0,
            });
        }
        let _ = std::fs::create_dir_all(&data_dir);
        let port_file = data_dir.join(MOBILE_PORT_FILENAME);
        if std::fs::write(&port_file, format!("PORT={port}\nIP={ip}\nTLS=1\n")).is_ok() {
            gestu_win::file_acl::tighten_private_file_acl(&port_file);
        }
        let state = Arc::new(ServerState {
            bridge,
            settings,
            pairing: pairing.clone(),
            window_expires: expires,
        });
        let join = tokio::spawn(async move {
            let capacity = Arc::new(tokio::sync::Semaphore::new(16));
            loop {
                let accepted = listener.accept().await;
                match accepted {
                    Ok((stream, _)) => {
                        let Ok(permit) = capacity.clone().try_acquire_owned() else {
                            continue;
                        };
                        let st = state.clone();
                        let acceptor = tls.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_connection(stream, st, acceptor).await;
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        let mut abort_slot = pairing.abort.lock().await;
        if let Some(old) = abort_slot.take() {
            old.abort();
        }
        *abort_slot = Some(join.abort_handle());
        drop(abort_slot);
        // S23 closer: if this window expires unpaired, shut the
        // listener down instead of leaving 0.0.0.0 bound until app
        // exit. Spawned on the controller runtime (this `block_on`
        // runs on it). The captured (code, expires) pair identifies
        // this window: after a successful pairing the window is
        // consumed (None) and the closer no-ops (the listener must
        // stay up for the paired device's authenticated requests);
        // after a re-pairing the stored window no longer matches
        // and the closer no-ops (the new listener, with its own
        // closer, is untouched).
        let closer_pairing = pairing.clone();
        let closer_code = code.clone();
        tokio::spawn(async move {
            let wake_at = expires + Duration::from_secs(1);
            let now = Instant::now();
            let wait = if wake_at > now {
                wake_at.duration_since(now)
            } else {
                Duration::ZERO
            };
            tokio::time::sleep(wait).await;
            // Hold the window lock across the check-and-abort so a
            // concurrent re-pairing cannot slip a new window +
            // listener in between the identity check and the abort.
            // Lock order window -> abort is safe: no other path
            // holds abort while taking window.
            let mut window_guard = closer_pairing.window.lock().await;
            if should_close_listener(window_guard.as_ref(), &closer_code, expires, Instant::now()) {
                *window_guard = None;
                let mut abort_slot = closer_pairing.abort.lock().await;
                if let Some(handle) = abort_slot.take() {
                    handle.abort();
                }
                drop(abort_slot);
                drop(window_guard);
                tracing::info!("mobile listener closed (pairing window expired)");
            }
        });
        Ok(LanOffer {
            address: format!("{ip}:{port}"),
            code,
            fingerprint: fingerprint(&cert),
        })
    })
}

async fn handle_connection(stream: TcpStream, state: Arc<ServerState>, tls: TlsAcceptor) {
    let _ = stream.set_nodelay(true);
    let Ok(Ok(mut stream)) = tokio::time::timeout(Duration::from_secs(5), tls.accept(stream)).await
    else {
        return;
    };
    let Ok(request) =
        tokio::time::timeout(Duration::from_secs(10), read_request(&mut stream)).await
    else {
        return;
    };
    let (status, body) = match request {
        Some(req) => route(&req, &state).await,
        None => (400, json!({ "error": "bad request" }).to_string()),
    };
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        write_response(&mut stream, status, &body),
    )
    .await;
}

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    query: String,
    auth: Option<String>,
    body: Vec<u8>,
}

async fn read_request(stream: &mut tokio_rustls::server::TlsStream<TcpStream>) -> Option<Request> {
    let mut reader = tokio::io::BufReader::new(stream);
    let mut first = String::new();
    if reader.read_line(&mut first).await.ok()? == 0 {
        return None;
    }
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    let mut content_length = 0usize;
    let mut auth: Option<String> = None;
    for _ in 0..MAX_HEADER_LINES {
        let mut line = String::new();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let t = line.trim_end_matches(['\r', '\n']);
                if t.is_empty() {
                    break;
                }
                if let Some((k, v)) = t.split_once(':') {
                    let kl = k.trim().to_ascii_lowercase();
                    if kl == "content-length" {
                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                    } else if kl == "authorization" {
                        auth = Some(v.trim().to_string());
                    }
                }
            }
        }
    }
    if content_length > MAX_BODY_BYTES {
        // Drain nothing: respond 400 via oversized sentinel body read
        // capped — signal by returning a request with a marker path.
        return Some(Request {
            method,
            path: "/__too_large".into(),
            query,
            auth,
            body: Vec::new(),
        });
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).await.ok()?;
    }
    Some(Request {
        method,
        path,
        query,
        auth,
        body,
    })
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key { Some(v.to_string()) } else { None }
    })
}

fn bearer_token(auth: &Option<String>) -> Option<String> {
    auth.as_deref()?
        .strip_prefix("Bearer ")
        .map(|t| t.trim().to_string())
}

fn authed(state: &ServerState, auth: &Option<String>) -> bool {
    let Some(token) = bearer_token(auth) else {
        return false;
    };
    let Some(device) = state
        .settings
        .find_paired_device_by_token_hash(&hash_token(&token))
    else {
        return false;
    };
    // S23: expired tokens (90d from pairing, see TOKEN_LIFETIME_MS)
    // are unauthorized, same 401 shape as an unknown token. Legacy
    // devices with no expiry (`None`) are unaffected.
    !token_expired(
        device.expires_at_epoch_ms,
        chrono::Utc::now().timestamp_millis(),
    )
}

async fn route(req: &Request, state: &Arc<ServerState>) -> (u16, String) {
    if req.path == "/__too_large" {
        return (400, json!({ "error": "request too large" }).to_string());
    }
    // Pairing is the only pre-auth route.
    if req.method == "POST" && req.path == "/pair" {
        return handle_pair(req, state).await;
    }
    if !authed(state, &req.auth) {
        return (401, json!({ "error": "unauthorized" }).to_string());
    }
    let bridge = &state.bridge;
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/needs-you") => (200, bridge.needs_you().to_string()),
        ("GET", "/projects") => (
            200,
            json!({ "ok": true, "projects": bridge.projects() }).to_string(),
        ),
        ("GET", "/tasks") => {
            let pid = query_param(&req.query, "project_id").unwrap_or_default();
            (
                200,
                json!({ "ok": true, "tasks": bridge.tasks(&pid) }).to_string(),
            )
        }
        ("POST", "/dispatch") => {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            let pid = v.get("project_id").and_then(|x| x.as_str()).unwrap_or("");
            let prompt = v.get("prompt").and_then(|x| x.as_str()).unwrap_or("");
            let title = v.get("title").and_then(|x| x.as_str()).unwrap_or("");
            let preset = v
                .get("preset")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            match bridge.start_dispatch(pid, title, prompt, preset) {
                Ok(task_id) => (202, json!({ "ok": true, "task_id": task_id }).to_string()),
                Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
            }
        }
        ("POST", "/approve") => {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            let gate = v.get("gate").and_then(|x| x.as_str()).unwrap_or("");
            let id = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            let approved = v.get("approve").and_then(|x| x.as_bool()).unwrap_or(false);
            // S54: edited plan approvals (phone editor over LAN too).
            let edited_steps: Vec<String> = v
                .get("edited_steps")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let result = if gate == "plan" && approved && !edited_steps.is_empty() {
                let edited_title = v.get("edited_title").and_then(|x| x.as_str()).unwrap_or("");
                bridge.approve_edited(gate, id, edited_title, edited_steps)
            } else {
                bridge.approve(gate, id, approved)
            };
            match result {
                Ok(resolved) => (200, json!({ "ok": true, "resolved": resolved }).to_string()),
                Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
            }
        }
        _ => (404, json!({ "error": "not found" }).to_string()),
    }
}

async fn handle_pair(req: &Request, state: &Arc<ServerState>) -> (u16, String) {
    let v: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
    let entered = v.get("code").and_then(|x| x.as_str()).unwrap_or("");
    let device_name = v
        .get("device_name")
        .and_then(|x| x.as_str())
        .unwrap_or("Phone")
        .to_string();
    let mut guard = state.pairing.window.lock().await;
    // A handshake begun on a previous listener cannot consume the new window.
    if guard
        .as_ref()
        .is_none_or(|w| w.expires != state.window_expires)
    {
        return (404, json!({ "error": "pairing window closed" }).to_string());
    }
    let Some(mut window) = guard.take() else {
        return (404, json!({ "error": "pairing window closed" }).to_string());
    };
    match pair_attempt(&mut window, entered, Instant::now()) {
        PairOutcome::Success => {
            // One-shot: window consumed.
            let token = gen_token();
            let device = state
                .settings
                .add_paired_device(&device_name, &hash_token(&token));
            (
                200,
                json!({ "ok": true, "token": token, "device_id": device.id }).to_string(),
            )
        }
        PairOutcome::Wrong { remaining } => {
            *guard = Some(window);
            (
                401,
                json!({ "error": "wrong code", "attempts_remaining": remaining }).to_string(),
            )
        }
        PairOutcome::Closed => (404, json!({ "error": "pairing window closed" }).to_string()),
    }
}

async fn write_response(
    stream: &mut tokio_rustls::server::TlsStream<TcpStream>,
    status: u16,
    body: &str,
) {
    let status_text = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.flush().await;
    // Graceful close (same RST-avoidance as the webhook listener).
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_win::debug_server::DebugBridge;

    fn window(attempts: u8, expires_in_secs: u64) -> PairWindow {
        PairWindow {
            code: "123456".into(),
            expires: Instant::now() + Duration::from_secs(expires_in_secs),
            attempts,
        }
    }

    #[test]
    fn pair_attempt_success_wrong_and_limits() {
        let now = Instant::now();
        let mut w = window(0, 60);
        assert_eq!(pair_attempt(&mut w, "123456", now), PairOutcome::Success);
        assert_eq!(
            pair_attempt(&mut w, "000000", now),
            PairOutcome::Wrong { remaining: 4 }
        );
        // Exhaust attempts: 4 more wrongs close it.
        for _ in 0..3 {
            assert!(matches!(
                pair_attempt(&mut w, "000000", now),
                PairOutcome::Wrong { .. }
            ));
        }
        assert_eq!(pair_attempt(&mut w, "000000", now), PairOutcome::Closed);
        // Correct code after close still closed; expired window closed.
        assert_eq!(pair_attempt(&mut w, "123456", now), PairOutcome::Closed);
        let mut expired = window(0, 0);
        assert_eq!(
            pair_attempt(&mut expired, "123456", Instant::now()),
            PairOutcome::Closed
        );
    }

    #[test]
    fn code_and_token_shapes() {
        let c = gen_code();
        assert_eq!(c.len(), 6);
        assert!(c.chars().all(|ch| ch.is_ascii_digit()), "{c}");
        let t = gen_token();
        assert_eq!(t.len(), 64);
        assert_ne!(gen_token(), gen_token());
    }

    #[test]
    fn token_expired_table() {
        // None = legacy device, never expires.
        assert!(!token_expired(None, 0));
        assert!(!token_expired(None, i64::MAX));
        // Past expiry -> expired; future -> valid.
        assert!(token_expired(Some(1_000), 1_001));
        assert!(!token_expired(Some(1_000), 999));
        // Boundary: exactly at expiry counts as expired (now >= t).
        assert!(token_expired(Some(1_000), 1_000));
    }

    #[test]
    fn should_close_listener_table() {
        let t0 = Instant::now();
        let fresh = PairWindow {
            code: "123456".into(),
            expires: t0 + Duration::from_secs(60),
            attempts: 0,
        };
        // No window (consumed by a successful pairing) -> never close.
        assert!(!should_close_listener(None, "123456", fresh.expires, t0));
        // Fresh matching window -> keep listening.
        assert!(!should_close_listener(
            Some(&fresh),
            "123456",
            fresh.expires,
            t0
        ));
        // Expired matching window, boundary inclusive -> close.
        assert!(should_close_listener(
            Some(&fresh),
            "123456",
            fresh.expires,
            fresh.expires
        ));
        assert!(should_close_listener(
            Some(&fresh),
            "123456",
            fresh.expires,
            fresh.expires + Duration::from_secs(1)
        ));
        // Different window (re-paired: different code and/or expiry)
        // -> old closer must not abort the new listener.
        let repaired = PairWindow {
            code: "999999".into(),
            expires: t0 + Duration::from_secs(180),
            attempts: 0,
        };
        assert!(!should_close_listener(
            Some(&repaired),
            "123456",
            fresh.expires,
            repaired.expires
        ));
        // Same code but different expiry instant (re-pair minted a
        // new window) -> still a different window.
        let repaired_same_code = PairWindow {
            code: "123456".into(),
            expires: t0 + Duration::from_secs(180),
            attempts: 0,
        };
        assert!(!should_close_listener(
            Some(&repaired_same_code),
            "123456",
            fresh.expires,
            repaired_same_code.expires
        ));
    }

    #[test]
    fn token_hash_is_stable_hex() {
        let h = hash_token("abc");
        assert_eq!(h.len(), 64);
        assert_eq!(h, hash_token("abc"));
        assert_ne!(h, hash_token("abd"));
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }

    struct FakeBridge;
    impl DebugBridge for FakeBridge {
        fn snapshot_state(&self) -> Value {
            json!({})
        }
        fn active_route(&self) -> String {
            "chat".into()
        }
        fn navigate(&self, _r: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_theme(&self, _t: &str) -> Result<(), String> {
            Ok(())
        }
        fn list_conversations(&self) -> Value {
            json!([])
        }
        fn invoke_tool(&self, _n: &str, _a: Value) -> Value {
            json!({})
        }
        fn request_quit(&self) {}
        fn needs_you(&self) -> Value {
            json!({ "ok": true, "approvals": 1, "awaiting_review": 0, "pending": [] })
        }
    }

    async fn raw_request(
        connector: &tokio_rustls::TlsConnector,
        port: u16,
        req: &str,
    ) -> (u16, String) {
        let socket = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let mut s = connector
            .connect("127.0.0.1".try_into().unwrap(), socket)
            .await
            .expect("TLS");
        s.write_all(req.as_bytes()).await.expect("write");
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.expect("read");
        let text = String::from_utf8_lossy(&resp).into_owned();
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|x| x.parse().ok())
            .expect("status line");
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    fn post(path: &str, token: Option<&str>, body: &str) -> String {
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn authed_rejects_expired_token_but_allows_legacy_none() {
        let settings = AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
        let pairing = Arc::new(MobilePairing::default());
        let state = ServerState {
            bridge: Arc::new(FakeBridge),
            settings: settings.clone(),
            pairing,
            window_expires: Instant::now(),
        };
        let token = "expired-token";
        let hash = hash_token(token);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let device = |expires_at_epoch_ms| gestu_storage::models::PairedDevice {
            id: "d1".into(),
            name: "Pixel".into(),
            token_hash: hash.clone(),
            created_at_epoch_ms: now_ms - 1_000,
            transport: "lan".into(),
            expires_at_epoch_ms,
        };
        // Expired token -> unauthorized.
        settings.set_paired_devices(&[device(Some(now_ms - 1))]);
        assert!(!authed(&state, &Some(format!("Bearer {token}"))));
        // Legacy device with no expiry -> still authorized.
        settings.set_paired_devices(&[device(None)]);
        assert!(authed(&state, &Some(format!("Bearer {token}"))));
        // Future expiry -> authorized; unknown token never is.
        settings.set_paired_devices(&[device(Some(now_ms + 60_000))]);
        assert!(authed(&state, &Some(format!("Bearer {token}"))));
        assert!(!authed(&state, &Some("Bearer nope".into())));
    }

    #[tokio::test]
    async fn pair_then_authed_needs_you_flow() {
        let settings = AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
        let pairing = Arc::new(MobilePairing::default());
        {
            let mut w = pairing.window.lock().await;
            *w = Some(PairWindow {
                code: "654321".into(),
                expires: Instant::now() + Duration::from_secs(60),
                attempts: 0,
            });
        }
        let (tls, cert) = lan_tls("127.0.0.1").unwrap();
        let (_, other_cert) = lan_tls("127.0.0.1").unwrap();
        assert_ne!(fingerprint(&cert), fingerprint(&other_cert));
        assert_eq!(fingerprint(&cert).split(' ').count(), 8);
        let connector_for = |cert| {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(cert).unwrap();
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
            tokio_rustls::TlsConnector::from(Arc::new(config))
        };
        let connector = connector_for(cert);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(ServerState {
            bridge: Arc::new(FakeBridge),
            settings: settings.clone(),
            pairing: pairing.clone(),
            window_expires: pairing.window.lock().await.as_ref().unwrap().expires,
        });
        let server = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let st = state.clone();
                        tokio::spawn(handle_connection(stream, st, tls.clone()));
                    }
                    Err(_) => break,
                }
            }
        });

        // Neither plain HTTP nor a mismatched TLS peer can spend a code attempt.
        let mut plain = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        plain
            .write_all(b"GET /needs-you HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut bytes = Vec::new();
        let _ = plain.read_to_end(&mut bytes).await;
        assert!(!bytes.starts_with(b"HTTP/"));
        let socket = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert!(
            connector_for(other_cert)
                .connect("127.0.0.1".try_into().unwrap(), socket)
                .await
                .is_err()
        );
        assert_eq!(pairing.window.lock().await.as_ref().unwrap().attempts, 0);

        // No token -> 401 on protected route.
        let (status, _) = raw_request(
            &connector,
            port,
            "GET /needs-you HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(status, 401);
        // Wrong code -> 401 with remaining attempts.
        let (status, body) = raw_request(
            &connector,
            port,
            &post("/pair", None, r#"{"code":"000000","device_name":"Pixel"}"#),
        )
        .await;
        assert_eq!(status, 401, "{body}");
        assert!(body.contains("attempts_remaining"), "{body}");
        // Right code -> token issued (window consumed).
        let (status, body) = raw_request(
            &connector,
            port,
            &post("/pair", None, r#"{"code":"654321","device_name":"Pixel"}"#),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let token = serde_json::from_str::<Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(token.len(), 64);
        // Re-pair with same code -> window closed 404.
        let (status, _) = raw_request(
            &connector,
            port,
            &post("/pair", None, r#"{"code":"654321","device_name":"Again"}"#),
        )
        .await;
        assert_eq!(status, 404);
        // Authed needs-you works; bad token does not.
        let (status, body) = raw_request(
            &connector, port,
            &format!("GET /needs-you HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"),
        ).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("\"approvals\""), "{body}");
        let (status, _) = raw_request(
            &connector, port,
            "GET /needs-you HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer deadbeef\r\nConnection: close\r\n\r\n",
        ).await;
        assert_eq!(status, 401);
        // Device persisted by hash only.
        let devices = settings.paired_devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].token_hash, hash_token(&token));
        assert_ne!(devices[0].token_hash, token);
        // S23: newly paired token carries the 90-day expiry.
        assert_eq!(
            devices[0].expires_at_epoch_ms,
            Some(devices[0].created_at_epoch_ms + gestu_storage::models::TOKEN_LIFETIME_MS)
        );

        server.abort();
    }
}
