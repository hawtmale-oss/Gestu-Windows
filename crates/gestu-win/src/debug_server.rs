use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rand::Rng;
use serde_json::{Value, json};

use crate::single_instance::constant_time_eq;

pub const DEBUG_PORT_FILENAME: &str = "debug.port";

/// Valid top-level desktop navigation routes accepted by `POST /navigate`.
pub const VALID_DEBUG_ROUTES: &[&str] = &[
    "chat", "today", "studio", "harness", "projects", "ledger", "settings",
];

/// Normalizes a debug `/navigate` route name against [`VALID_DEBUG_ROUTES`].
pub fn normalize_debug_route(route: &str) -> Option<&'static str> {
    let trimmed = route.trim();
    VALID_DEBUG_ROUTES
        .iter()
        .copied()
        .find(|valid| valid.eq_ignore_ascii_case(trimmed))
}

pub trait DebugBridge: Send + Sync {
    fn snapshot_state(&self) -> Value;
    fn active_route(&self) -> String;
    fn navigate(&self, route: &str) -> Result<(), String>;
    fn set_theme(&self, theme_name: &str) -> Result<(), String>;
    fn list_conversations(&self) -> Value;
    fn invoke_tool(&self, name: &str, args: Value) -> Value;
    fn request_quit(&self);
    /// Drives a named UI action (open a picker, pick a model, send a message…) for automated
    /// end-to-end checks of the running app.
    fn ui_action(&self, action: &str, _args: Value) -> Value {
        json!({ "ok": false, "error": format!("Unsupported UI action: {action}") })
    }
    // --- S8 agent-CLI surface (defaults keep older bridges compiling) ---
    fn projects(&self) -> Value {
        json!({ "ok": false, "error": "projects not implemented on this bridge" })
    }
    fn tasks(&self, _project_id: &str) -> Value {
        json!({ "ok": false, "error": "tasks not implemented on this bridge" })
    }
    fn needs_you(&self) -> Value {
        json!({ "ok": false, "error": "needs-you not implemented on this bridge" })
    }
    fn start_dispatch(
        &self,
        _project_id: &str,
        _title: &str,
        _prompt: &str,
        _preset: Option<String>,
    ) -> Result<String, String> {
        Err("dispatch not implemented on this bridge".into())
    }
    fn approve(&self, _gate: &str, _id: u64, _approved: bool) -> Result<bool, String> {
        Err("approve not implemented on this bridge".into())
    }
}

pub struct DesktopDebugServer {
    pub port: u16,
    pub token: String,
    port_file: PathBuf,
    closed: Arc<AtomicBool>,
}

impl DesktopDebugServer {
    pub fn start(data_dir: &Path, bridge: Arc<dyn DebugBridge>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let mut token_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut token_bytes);
        let token = hex::encode(token_bytes);

        let port_file = data_dir.join(DEBUG_PORT_FILENAME);
        let _ = fs::create_dir_all(data_dir);
        fs::write(&port_file, format!("PORT={port}\nTOKEN={token}\n"))?;

        let started_at = Instant::now();
        let closed = Arc::new(AtomicBool::new(false));
        let closed_bg = closed.clone();
        let expected_token = token.clone();
        let data_dir_str = data_dir.display().to_string();

        std::thread::Builder::new()
            .name("gestu-debug-server".into())
            .spawn(move || {
                while !closed_bg.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            handle_connection(
                                &mut stream,
                                &expected_token,
                                &bridge,
                                &data_dir_str,
                                started_at,
                            );
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            port,
            token,
            port_file,
            closed,
        })
    }

    pub fn shutdown(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = fs::remove_file(&self.port_file);
        }
    }
}

impl Drop for DesktopDebugServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn handle_connection(
    stream: &mut std::net::TcpStream,
    expected_token: &str,
    bridge: &Arc<dyn DebugBridge>,
    data_dir: &str,
    started_at: Instant,
) {
    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.trim().is_empty() {
        return;
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        write_http(stream, 400, &json!({ "ok": false, "error": "Bad request line" }).to_string());
        return;
    }
    let method = parts[0];
    let raw_target = parts[1];
    let path = raw_target.split('?').next().unwrap_or(raw_target);
    let query = raw_target.split_once('?').map(|(_, q)| q).unwrap_or("");

    let mut content_length = 0usize;
    let mut auth_header: Option<String> = None;
    let mut expect_continue = false;

    loop {
        let mut hline = String::new();
        match reader.read_line(&mut hline) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let t = hline.trim_end_matches(['\r', '\n']);
                if t.is_empty() {
                    break;
                }
                if let Some((k, v)) = t.split_once(':') {
                    let kl = k.trim().to_ascii_lowercase();
                    if kl == "content-length" {
                        content_length = v.trim().parse::<usize>().unwrap_or(0).min(512 * 1024);
                    } else if kl == "authorization" {
                        auth_header = Some(v.trim().to_string());
                    } else if kl == "expect" && v.trim().eq_ignore_ascii_case("100-continue") {
                        expect_continue = true;
                    }
                }
            }
        }
    }

    if !is_authorized(auth_header.as_deref(), expected_token) {
        write_http(
            stream,
            401,
            &json!({ "ok": false, "error": "Unauthorized" }).to_string(),
        );
        return;
    }

    if expect_continue && content_length > 0 {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body_bytes).is_err() {
        write_http(
            stream,
            400,
            &json!({ "ok": false, "error": "Incomplete body" }).to_string(),
        );
        return;
    }
    let body_str = String::from_utf8_lossy(&body_bytes);
    let body_json: Value = serde_json::from_str(&body_str).unwrap_or_else(|_| json!({}));

    let (status, resp_body) = match (method, path) {
        ("GET", "/health") => (
            200,
            json!({
                "ok": true,
                "pid": std::process::id(),
                "uptimeMs": started_at.elapsed().as_millis() as u64,
                "dataDir": data_dir,
                "activeRoute": bridge.active_route(),
            })
            .to_string(),
        ),
        ("GET", "/state") => (200, bridge.snapshot_state().to_string()),
        ("POST", "/navigate") | ("POST", "/ui/navigate") => {
            let route = body_json
                .get("route")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match normalize_debug_route(route) {
                Some(canonical) => match bridge.navigate(canonical) {
                    Ok(()) => (
                        200,
                        json!({ "ok": true, "activeRoute": bridge.active_route() }).to_string(),
                    ),
                    Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
                },
                None => (
                    400,
                    json!({
                        "ok": false,
                        "error": format!(
                            "Unknown route: '{route}' (expected {})",
                            VALID_DEBUG_ROUTES.join("|")
                        )
                    })
                    .to_string(),
                ),
            }
        }
        ("POST", "/theme") => {
            let theme = body_json
                .get("theme")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match bridge.set_theme(theme) {
                Ok(()) => (
                    200,
                    json!({ "ok": true, "theme": theme }).to_string(),
                ),
                Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
            }
        }
        ("GET", "/conversations") => (
            200,
            json!({ "ok": true, "conversations": bridge.list_conversations() }).to_string(),
        ),
        ("POST", "/tools/invoke") | ("POST", "/tool/test") => {
            let name = body_json
                .get("name")
                .or_else(|| body_json.get("tool"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = body_json
                .get("args")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if name.is_empty() {
                (400, json!({ "ok": false, "error": "Missing tool name" }).to_string())
            } else {
                let res = bridge.invoke_tool(name, args);
                (200, res.to_string())
            }
        }
        ("POST", "/ui/action") => {
            let action = body_json
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = body_json.get("args").cloned().unwrap_or_else(|| json!({}));
            (200, bridge.ui_action(action, args).to_string())
        }
        ("GET", "/projects") => (
            200,
            json!({ "ok": true, "projects": bridge.projects() }).to_string(),
        ),
        ("GET", "/tasks") => {
            let project_id = query_param(query, "project_id").unwrap_or_default();
            (
                200,
                json!({ "ok": true, "tasks": bridge.tasks(&project_id) }).to_string(),
            )
        }
        ("GET", "/needs-you") => (200, bridge.needs_you().to_string()),
        ("POST", "/dispatch") => {
            let project_id_str = body_json.get("project_id").and_then(|v| v.as_str()).unwrap_or("");
            let prompt = body_json.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
            let title = body_json.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let preset = body_json
                .get("preset")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            match bridge.start_dispatch(project_id_str, title, prompt, preset) {
                Ok(task_id) => (202, json!({ "ok": true, "task_id": task_id }).to_string()),
                Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
            }
        }
        ("POST", "/approve") => {
            let gate = body_json.get("gate").and_then(|v| v.as_str()).unwrap_or("");
            let id = body_json.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let approved = body_json
                .get("approve")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match bridge.approve(gate, id, approved) {
                Ok(resolved) => (
                    200,
                    json!({ "ok": true, "resolved": resolved }).to_string(),
                ),
                Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
            }
        }
        ("POST", "/quit") | ("POST", "/app/quit") => {
            bridge.request_quit();
            (200, json!({ "ok": true, "quitting": true }).to_string())
        }
        _ => (
            404,
            json!({ "ok": false, "error": format!("Unknown debug endpoint: {method} {path}") })
                .to_string(),
        ),
    };

    write_http(stream, status, &resp_body);
}

fn is_authorized(header: Option<&str>, expected_token: &str) -> bool {
    let Some(raw) = header else {
        return false;
    };
    let Some(token) = raw.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(token.trim().as_bytes(), expected_token.as_bytes())
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            Some(v.to_string())
        } else {
            None
        }
    })
}

fn write_http(stream: &mut std::net::TcpStream, status: u16, json_body: &str) {
    let status_text = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let bytes = json_body.as_bytes();
    let header = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(bytes);
    let _ = stream.flush();
}
