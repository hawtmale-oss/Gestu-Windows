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
    /// S54: approve a plan gate with amended title/steps (phone edit).
    fn approve_edited(
        &self,
        _gate: &str,
        _id: u64,
        _title: &str,
        _steps: Vec<String>,
    ) -> Result<bool, String> {
        Err("editing plan approvals not implemented on this bridge".into())
    }
    /// S22: begin relay pairing; returns the 6-digit code to display.
    fn relay_pair_start(&self) -> Result<String, String> {
        Err("relay pairing not implemented on this bridge".into())
    }
    /// Navigate the built-in browser pane (address text normalized by the impl).
    fn browser_navigate(&self, _url: &str) -> bool {
        false
    }
    /// Public bot-ingress hook URL template for this desktop, if known.
    fn bot_hook_url(&self) -> Option<String> {
        None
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
        crate::file_acl::tighten_private_file_acl(&port_file);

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
                            let expected = expected_token.clone();
                            let bridge_c = bridge.clone();
                            let data_dir_c = data_dir_str.clone();
                            let _ = std::thread::Builder::new()
                                .name("gestu-debug-req".into())
                                .spawn(move || {
                                    let _ = stream.set_nonblocking(false);
                                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                                    handle_connection(
                                        &mut stream,
                                        &expected,
                                        &bridge_c,
                                        &data_dir_c,
                                        started_at,
                                    );
                                });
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
        write_http(
            stream,
            400,
            &json!({ "ok": false, "error": "Bad request line" }).to_string(),
        );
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
                Ok(()) => (200, json!({ "ok": true, "theme": theme }).to_string()),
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
            let args = body_json.get("args").cloned().unwrap_or_else(|| json!({}));
            if name.is_empty() {
                (
                    400,
                    json!({ "ok": false, "error": "Missing tool name" }).to_string(),
                )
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
            let project_id_str = body_json
                .get("project_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let prompt = body_json
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let title = body_json
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("");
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
                Ok(resolved) => (200, json!({ "ok": true, "resolved": resolved }).to_string()),
                Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
            }
        }
        ("POST", "/relay/pair/start") => match bridge.relay_pair_start() {
            Ok(code) => (200, json!({ "ok": true, "code": code }).to_string()),
            Err(e) => (400, json!({ "ok": false, "error": e }).to_string()),
        },
        ("POST", "/browser/navigate") => {
            let url = body_json.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if bridge.browser_navigate(url) {
                (200, json!({ "ok": true, "url": url }).to_string())
            } else {
                (
                    400,
                    json!({ "ok": false, "error": "invalid or unsupported URL" }).to_string(),
                )
            }
        }
        ("GET", "/bot/hook-url") => match bridge.bot_hook_url() {
            Some(u) => (200, json!({ "ok": true, "hook_url": u }).to_string()),
            None => (
                404,
                json!({ "ok": false, "error": "no relay pairing on this bridge" }).to_string(),
            ),
        },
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
        if k == key { Some(v.to_string()) } else { None }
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
    // Half-close + brief drain: dropping the socket with unread client
    // bytes in flight can RST-clobber this response (scheduler webhook
    // precedent). The read timeout bounds the drain.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut sink = [0u8; 1024];
    let _ = stream.read(&mut sink);
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::Mutex;

    use serde_json::{Value, json};

    use super::*;

    /// Bridge implementing only the required methods (S8 defaults apply).
    struct MinimalBridge;
    impl DebugBridge for MinimalBridge {
        fn snapshot_state(&self) -> Value {
            json!({ "ok": true })
        }
        fn active_route(&self) -> String {
            "chat".into()
        }
        fn navigate(&self, _route: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_theme(&self, _theme: &str) -> Result<(), String> {
            Ok(())
        }
        fn list_conversations(&self) -> Value {
            json!([])
        }
        fn invoke_tool(&self, _name: &str, _args: Value) -> Value {
            json!({})
        }
        fn request_quit(&self) {}
    }

    /// Bridge overriding every S8 method; records dispatch/approve calls.
    #[derive(Default)]
    struct FullBridge {
        dispatched: Mutex<Vec<(String, String, String, Option<String>)>>,
        approved: Mutex<Vec<(String, u64, bool)>>,
    }
    impl DebugBridge for FullBridge {
        fn snapshot_state(&self) -> Value {
            json!({ "ok": true })
        }
        fn active_route(&self) -> String {
            "chat".into()
        }
        fn navigate(&self, _route: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_theme(&self, _theme: &str) -> Result<(), String> {
            Ok(())
        }
        fn list_conversations(&self) -> Value {
            json!([])
        }
        fn invoke_tool(&self, _name: &str, _args: Value) -> Value {
            json!({})
        }
        fn request_quit(&self) {}
        fn projects(&self) -> Value {
            json!([{ "id": "p1", "name": "Alpha", "root_path": "C:\\alpha" }])
        }
        fn tasks(&self, project_id: &str) -> Value {
            json!([{
                "id": "t1",
                "title": "Fix it",
                "status": "awaiting_review",
                "safety_preset": "standard",
                "conversation_id": Value::Null,
                "project_id_seen": project_id,
            }])
        }
        fn needs_you(&self) -> Value {
            json!({
                "approvals": 1,
                "awaiting_review": 2,
                "pending": [{ "gate": "action", "id": 7, "summary": "Run it" }],
            })
        }
        fn start_dispatch(
            &self,
            project_id: &str,
            title: &str,
            prompt: &str,
            preset: Option<String>,
        ) -> Result<String, String> {
            if preset.as_deref() == Some("bogus") {
                return Err("Unknown preset 'bogus'. Use safe, standard or full_access.".into());
            }
            self.dispatched.lock().unwrap().push((
                project_id.to_string(),
                title.to_string(),
                prompt.to_string(),
                preset,
            ));
            Ok("task-123".into())
        }
        fn approve(&self, gate: &str, id: u64, approved: bool) -> Result<bool, String> {
            if gate == "bogus" {
                return Err("Unknown gate 'bogus'. Use action, root, memory, plan or soul.".into());
            }
            self.approved
                .lock()
                .unwrap()
                .push((gate.to_string(), id, approved));
            Ok(id == 7)
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("gestu-dbg-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn raw(
        port: u16,
        token: Option<&str>,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> (u16, Value) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\n{auth}");
        if let Some(b) = body {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                b.len()
            ));
        }
        req.push_str("Connection: close\r\n\r\n");
        if let Some(b) = body {
            req.push_str(b);
        }
        s.write_all(req.as_bytes()).expect("write");
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).expect("read");
        let text = String::from_utf8_lossy(&resp).into_owned();
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|x| x.parse().ok())
            .expect("status line");
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
        let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        (status, v)
    }

    #[test]
    fn s8_routes_require_auth_and_return_shapes() {
        let dir = temp_dir("full");
        let bridge = Arc::new(FullBridge::default());
        let srv = DesktopDebugServer::start(&dir, bridge.clone()).expect("start");
        let tok = srv.token.clone();

        // Every new route rejects missing AND wrong auth (same bearer
        // check that runs before routing for all endpoints).
        for (method, path, body) in [
            ("GET", "/projects", None),
            ("GET", "/tasks?project_id=p1", None),
            ("GET", "/needs-you", None),
            (
                "POST",
                "/dispatch",
                Some(r#"{"project_id":"p1","prompt":"hi"}"#),
            ),
            (
                "POST",
                "/approve",
                Some(r#"{"gate":"action","id":7,"approve":true}"#),
            ),
        ] {
            let (status, _) = raw(srv.port, None, method, path, body);
            assert_eq!(status, 401, "{method} {path} without token");
            let (status, _) = raw(srv.port, Some("wrong-token"), method, path, body);
            assert_eq!(status, 401, "{method} {path} with wrong token");
        }

        let (status, v) = raw(srv.port, Some(&tok), "GET", "/projects", None);
        assert_eq!(status, 200);
        assert_eq!(v["projects"][0]["id"], "p1");
        assert_eq!(v["projects"][0]["root_path"], "C:\\alpha");

        // Query param parsed off raw_target like the existing '?' split.
        let (status, v) = raw(srv.port, Some(&tok), "GET", "/tasks?project_id=p1", None);
        assert_eq!(status, 200);
        assert_eq!(v["tasks"][0]["status"], "awaiting_review");
        assert_eq!(v["tasks"][0]["project_id_seen"], "p1");

        let (status, v) = raw(srv.port, Some(&tok), "GET", "/needs-you", None);
        assert_eq!(status, 200);
        assert_eq!(v["approvals"], 1);
        assert_eq!(v["awaiting_review"], 2);
        assert_eq!(v["pending"][0]["gate"], "action");
        assert_eq!(v["pending"][0]["id"], 7);

        let (status, v) = raw(
            srv.port,
            Some(&tok),
            "POST",
            "/dispatch",
            Some(r#"{"project_id":"p1","prompt":"Fix it","preset":"safe"}"#),
        );
        assert_eq!(status, 202);
        assert_eq!(v["task_id"], "task-123");
        assert_eq!(
            bridge.dispatched.lock().unwrap().as_slice(),
            [("p1".into(), "".into(), "Fix it".into(), Some("safe".into()))]
        );

        // Bridge validation errors surface as 400 {error}.
        let (status, v) = raw(
            srv.port,
            Some(&tok),
            "POST",
            "/dispatch",
            Some(r#"{"project_id":"p1","prompt":"Fix it","preset":"bogus"}"#),
        );
        assert_eq!(status, 400);
        assert!(v["error"].as_str().unwrap_or("").contains("Unknown preset"));

        let (status, v) = raw(
            srv.port,
            Some(&tok),
            "POST",
            "/approve",
            Some(r#"{"gate":"action","id":7,"approve":true}"#),
        );
        assert_eq!(status, 200);
        assert_eq!(v["resolved"], true);

        let (status, v) = raw(
            srv.port,
            Some(&tok),
            "POST",
            "/approve",
            Some(r#"{"gate":"bogus","id":7,"approve":true}"#),
        );
        assert_eq!(status, 400);
        assert!(v["error"].as_str().unwrap_or("").contains("Unknown gate"));

        drop(srv);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn s8_defaults_answer_not_implemented() {
        let dir = temp_dir("minimal");
        let srv = DesktopDebugServer::start(&dir, Arc::new(MinimalBridge)).expect("start");
        let tok = srv.token.clone();

        let (status, v) = raw(
            srv.port,
            Some(&tok),
            "POST",
            "/dispatch",
            Some(r#"{"project_id":"p1","prompt":"hi"}"#),
        );
        assert_eq!(status, 400);
        assert!(
            v["error"]
                .as_str()
                .unwrap_or("")
                .contains("not implemented"),
            "{v}"
        );

        let (status, v) = raw(
            srv.port,
            Some(&tok),
            "POST",
            "/approve",
            Some(r#"{"gate":"action","id":1,"approve":true}"#),
        );
        assert_eq!(status, 400);
        assert!(
            v["error"]
                .as_str()
                .unwrap_or("")
                .contains("not implemented"),
            "{v}"
        );

        // Value-returning defaults keep routes answering (empty/error body).
        let (status, v) = raw(srv.port, Some(&tok), "GET", "/projects", None);
        assert_eq!(status, 200);
        assert!(
            v["projects"]["error"]
                .as_str()
                .unwrap_or("")
                .contains("not implemented"),
            "{v}"
        );
        let (status, v) = raw(srv.port, Some(&tok), "GET", "/needs-you", None);
        assert_eq!(status, 200);
        assert!(
            v["error"]
                .as_str()
                .unwrap_or("")
                .contains("not implemented"),
            "{v}"
        );

        drop(srv);
        let _ = fs::remove_dir_all(&dir);
    }
}
