//! Google Chrome Debug Mode (Chromium DevTools Protocol / CDP) automation backend.
//!
//! Lets Gestu's native `browser_*` tools control a real Google Chrome (or Edge/Brave) window over
//! `http://127.0.0.1:<port>` + WebSocket CDP (`ws://127.0.0.1:<port>/devtools/page/<id>`), just
//! like Antigravity's browser agent:
//! - Reuses all of Gestu's compact DOM snapshot, ad/dupe filtering, label typing, and coordinate
//!   mapping helpers from `crate::browser_pane`.
//! - Dispatches genuine Chromium `Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`, and
//!   `Page.captureScreenshot` directly to the Chrome tab without moving the user's Windows cursor
//!   or stealing OS focus.
//! - Supports auto-launching Chrome with `--remote-debugging-port=<port>` and a dedicated
//!   persistent automation profile (`<Gestu Data>\chrome-debug-profile`, required by Chrome 136+
//!   so remote debugging works even alongside the user's normal Chrome windows).
//! - Full multi-tab control (`browser_tabs`: list / new / switch / close).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use gestu_storage::settings::AppSettings;
use gestu_tools::browser::BrowserPointerAction;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::browser_pane::{
    CdpKeySpec, click_script, eval_user_script, normalize_address, parse_cdp_key_spec,
    scroll_script, snapshot_script, type_script,
};

const CHROME_PROFILE_DIR_NAME: &str = "chrome-debug-profile";

static ACTIVE_TARGET_ID: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static NEXT_CDP_ID: AtomicU64 = AtomicU64::new(1);

fn active_target_slot() -> &'static Mutex<Option<String>> {
    ACTIVE_TARGET_ID.get_or_init(|| Mutex::new(None))
}

fn cdp_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChromeTabInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(default, rename = "type")]
    pub target_type: String,
    #[serde(default, rename = "webSocketDebuggerUrl")]
    pub ws_url: String,
}

#[derive(Debug, Clone)]
pub struct ChromeProbeStatus {
    pub connected: bool,
    pub port: u16,
    pub browser_version: String,
    pub tabs: Vec<ChromeTabInfo>,
    pub detected_exe: Option<PathBuf>,
    pub error: Option<String>,
}

/// Locates Google Chrome (or Chromium-based fallback if Chrome is not installed).
pub fn find_chrome_executable(custom_path: &str) -> Option<PathBuf> {
    let trimmed = custom_path.trim().trim_matches('"');
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut candidates: Vec<PathBuf> = vec![
        PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
    ];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(&local)
                .join("Google")
                .join("Chrome")
                .join("Application")
                .join("chrome.exe"),
        );
        candidates.push(
            PathBuf::from(&local)
                .join("Chromium")
                .join("Application")
                .join("chrome.exe"),
        );
    }
    // Chromium fallbacks if Google Chrome isn't installed on the machine.
    candidates.push(PathBuf::from(
        r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ));

    candidates.into_iter().find(|p| p.is_file())
}

pub fn chrome_profile_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(CHROME_PROFILE_DIR_NAME)
}

/// Probes `http://127.0.0.1:<port>/json/version` and `/json/list` to check if Chrome Debug Mode
/// is reachable right now.
pub async fn probe_chrome(port: u16, custom_exe: &str) -> ChromeProbeStatus {
    let detected_exe = find_chrome_executable(custom_exe);
    let client = cdp_http_client();
    let ver_url = format!("http://127.0.0.1:{port}/json/version");
    let ver_resp = match client.get(&ver_url).send().await {
        Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
        Ok(r) => {
            return ChromeProbeStatus {
                connected: false,
                port,
                browser_version: String::new(),
                tabs: Vec::new(),
                detected_exe,
                error: Some(format!("HTTP {} from Chrome debug port {port}", r.status())),
            };
        }
        Err(_) => {
            return ChromeProbeStatus {
                connected: false,
                port,
                browser_version: String::new(),
                tabs: Vec::new(),
                detected_exe,
                error: Some(format!("Chrome debug port {port} is not listening.")),
            };
        }
    };
    let browser_version = ver_resp
        .as_ref()
        .and_then(|v| v.get("Browser"))
        .and_then(|v| v.as_str())
        .unwrap_or("Chrome CDP")
        .to_string();

    let tabs = list_page_tabs(&client, port).await.unwrap_or_default();
    ChromeProbeStatus {
        connected: true,
        port,
        browser_version,
        tabs,
        detected_exe,
        error: None,
    }
}

/// Launches Google Chrome in Debug Mode (`--remote-debugging-port=<port>`) using a dedicated
/// persistent profile under `<data_dir>\chrome-debug-profile`, then waits up to 8s for CDP ready.
pub async fn launch_chrome_debug(
    port: u16,
    data_dir: &Path,
    custom_exe: &str,
    initial_url: Option<&str>,
) -> Result<ChromeProbeStatus, String> {
    let existing = probe_chrome(port, custom_exe).await;
    if existing.connected {
        if let Some(url) = initial_url
            && let Some(norm) = normalize_address(url)
        {
            let _ = open_new_tab(&cdp_http_client(), port, &norm).await;
        }
        return Ok(probe_chrome(port, custom_exe).await);
    }

    let exe = find_chrome_executable(custom_exe).ok_or_else(|| {
        "Could not find Google Chrome (or Edge/Brave). Set the Chrome executable path in Settings -> Integrations -> Browser Automation."
            .to_string()
    })?;
    let profile = chrome_profile_dir(data_dir);
    let _ = std::fs::create_dir_all(&profile);

    let mut cmd = std::process::Command::new(&exe);
    cmd.arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--remote-allow-origins=*");
    if let Some(url) = initial_url
        && let Some(norm) = normalize_address(url)
    {
        cmd.arg(norm);
    } else {
        cmd.arg("about:blank");
    }

    cmd.spawn()
        .map_err(|e| format!("Failed to launch Chrome ({}): {e}", exe.display()))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let status = probe_chrome(port, custom_exe).await;
        if status.connected {
            return Ok(status);
        }
    }

    Err(format!(
        "Launched Chrome ({}) but debug port {port} did not respond within 9s. \
         Try closing any stuck debug-profile Chrome window or using a different port in Settings.",
        exe.display()
    ))
}

async fn ensure_chrome_ready(settings: &AppSettings, data_dir: &Path) -> Result<u16, String> {
    let port = settings.chrome_debug_port();
    let custom_exe = settings.chrome_exe_path();
    let probe = probe_chrome(port, &custom_exe).await;
    if probe.connected {
        return Ok(port);
    }
    if settings.chrome_auto_launch() {
        launch_chrome_debug(port, data_dir, &custom_exe, None).await?;
        Ok(port)
    } else {
        Err(format!(
            "Google Chrome Debug Mode is not listening on 127.0.0.1:{port}. \
             Click 'Launch Chrome (Debug)' in Settings -> Integrations -> Browser Automation, \
             run `/chrome`, or start Chrome with `--remote-debugging-port={port} --user-data-dir=<profile>`."
        ))
    }
}

async fn list_page_tabs(client: &reqwest::Client, port: u16) -> Result<Vec<ChromeTabInfo>, String> {
    let url = format!("http://127.0.0.1:{port}/json/list");
    let raw = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to reach Chrome CDP on port {port}: {e}"))?
        .json::<Vec<ChromeTabInfo>>()
        .await
        .map_err(|e| format!("Invalid tab list from Chrome CDP: {e}"))?;
    Ok(raw
        .into_iter()
        .filter(|t| {
            t.target_type == "page"
                && !t.ws_url.is_empty()
                && !t.url.starts_with("devtools://")
                && !t.url.starts_with("chrome-extension://")
        })
        .collect())
}

async fn open_new_tab(
    client: &reqwest::Client,
    port: u16,
    url: &str,
) -> Result<ChromeTabInfo, String> {
    let encoded: String = url::form_urlencoded::byte_serialize(url.as_bytes()).collect();
    let endpoint = format!("http://127.0.0.1:{port}/json/new?{encoded}");
    // Chrome 111+ prefers PUT /json/new; older Chromium accepted GET.
    let resp = match client.put(&endpoint).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => client
            .get(&endpoint)
            .send()
            .await
            .map_err(|e| format!("Failed to open new Chrome tab: {e}"))?,
    };
    if !resp.status().is_success() {
        return Err(format!(
            "Chrome rejected opening a new tab (HTTP {})",
            resp.status()
        ));
    }
    let tab = resp
        .json::<ChromeTabInfo>()
        .await
        .map_err(|e| format!("Invalid new-tab JSON from Chrome: {e}"))?;
    if let Ok(mut g) = active_target_slot().lock() {
        *g = Some(tab.id.clone());
    }
    Ok(tab)
}

async fn resolve_active_tab(port: u16) -> Result<ChromeTabInfo, String> {
    let client = cdp_http_client();
    let tabs = list_page_tabs(&client, port).await?;
    if let Some(id) = gestu_tools::control::tab() {
        return tabs
            .into_iter()
            .find(|t| t.id == id)
            .ok_or_else(|| "The requested browser tab is no longer open.".into());
    }
    let wanted = active_target_slot().lock().ok().and_then(|g| g.clone());
    if let Some(id) = wanted
        && let Some(found) = tabs.iter().find(|t| t.id == id)
    {
        return Ok(found.clone());
    }
    if let Some(first) = tabs.into_iter().next() {
        if let Ok(mut g) = active_target_slot().lock() {
            *g = Some(first.id.clone());
        }
        return Ok(first);
    }
    open_new_tab(&client, port, "about:blank").await
}

// ---------------------------------------------------------------------------
// Minimal, zero-dependency RFC 6455 Loopback WebSocket Client for Chrome CDP
// ---------------------------------------------------------------------------

struct CdpWsClient {
    stream: TcpStream,
    read_buf: Vec<u8>,
}

fn validate_loopback_ws_url(ws_url: &str) -> Result<(String, u16, String), String> {
    let parsed = url::Url::parse(ws_url).map_err(|e| format!("Invalid CDP WebSocket URL: {e}"))?;
    if parsed.scheme() != "ws" {
        return Err(format!(
            "Unsupported CDP WebSocket scheme '{}'",
            parsed.scheme()
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "CDP WebSocket URL missing host".to_string())?;
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    if !is_loopback {
        return Err(format!(
            "Refusing non-loopback Chrome CDP WebSocket host '{host}'"
        ));
    }
    let port = parsed
        .port()
        .ok_or_else(|| "CDP WebSocket URL missing port".to_string())?;
    let mut path = parsed.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }
    Ok((host.to_string(), port, path))
}

fn encode_client_ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0F)); // FIN=1
    let len = payload.len();
    if len <= 125 {
        out.push(0x80 | (len as u8));
    } else if len <= 65_535 {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask: [u8; 4] = rand::random();
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

impl CdpWsClient {
    async fn connect(ws_url: &str) -> Result<Self, String> {
        let (host, port, path) = validate_loopback_ws_url(ws_url)?;
        let addr = format!("{host}:{port}");
        let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| format!("Timed out connecting to Chrome CDP at {addr}"))?
            .map_err(|e| format!("Failed connecting to Chrome CDP at {addr}: {e}"))?;
        let _ = stream.set_nodelay(true);

        let key_bytes: [u8; 16] = rand::random();
        let ws_key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host}:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("Failed writing CDP WebSocket handshake: {e}"))?;

        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if buf.len() > 16_384 {
                return Err("Chrome CDP handshake response too large".into());
            }
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp))
                .await
                .map_err(|_| "Timed out waiting for Chrome CDP WebSocket upgrade".to_string())?
                .map_err(|e| format!("Failed reading Chrome CDP handshake: {e}"))?;
            if n == 0 {
                return Err("Chrome closed connection during CDP WebSocket handshake".into());
            }
            buf.extend_from_slice(&tmp[..n]);
        };

        let header_str = String::from_utf8_lossy(&buf[..header_end]);
        let status_line = header_str.lines().next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(format!(
                "Chrome CDP WebSocket upgrade rejected: {status_line}"
            ));
        }

        let leftover = buf.split_off(header_end);
        Ok(Self {
            stream,
            read_buf: leftover,
        })
    }

    async fn read_exact_buffered(&mut self, n: usize) -> Result<Vec<u8>, String> {
        while self.read_buf.len() < n {
            let mut tmp = [0u8; 8192];
            let got = self
                .stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("Chrome CDP WebSocket read error: {e}"))?;
            if got == 0 {
                return Err("Chrome closed CDP WebSocket connection.".into());
            }
            self.read_buf.extend_from_slice(&tmp[..got]);
        }
        Ok(self.read_buf.drain(..n).collect())
    }

    async fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>), String> {
        let hdr = self.read_exact_buffered(2).await?;
        let fin = (hdr[0] & 0x80) != 0;
        let opcode = hdr[0] & 0x0F;
        let masked = (hdr[1] & 0x80) != 0;
        let len_code = (hdr[1] & 0x7F) as u64;
        let payload_len: usize = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let ext = self.read_exact_buffered(2).await?;
                u16::from_be_bytes([ext[0], ext[1]]) as usize
            }
            127 => {
                let ext = self.read_exact_buffered(8).await?;
                let v = u64::from_be_bytes([
                    ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
                ]);
                if v > 32 * 1024 * 1024 {
                    return Err("Chrome CDP WebSocket frame exceeded 32 MB safety cap".into());
                }
                v as usize
            }
            _ => unreachable!(),
        };
        let mask_key = if masked {
            let m = self.read_exact_buffered(4).await?;
            Some([m[0], m[1], m[2], m[3]])
        } else {
            None
        };
        let mut payload = self.read_exact_buffered(payload_len).await?;
        if let Some(mask) = mask_key {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        Ok((fin, opcode, payload))
    }

    async fn read_text_message(&mut self) -> Result<String, String> {
        let mut message = Vec::new();
        let mut in_fragment = false;
        loop {
            let (fin, opcode, payload) = self.read_frame().await?;
            match opcode {
                0x1 => {
                    // Text frame
                    message.clear();
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message)
                            .map_err(|e| format!("Invalid UTF-8 from Chrome CDP: {e}"));
                    }
                    in_fragment = true;
                }
                0x0 if in_fragment => {
                    // Continuation frame
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message)
                            .map_err(|e| format!("Invalid UTF-8 from Chrome CDP: {e}"));
                    }
                }
                0x9 => {
                    // Ping -> Pong
                    let pong = encode_client_ws_frame(0xA, &payload);
                    let _ = self.stream.write_all(&pong).await;
                }
                0xA => {} // Pong
                0x8 => return Err("Chrome closed the tab/WebSocket session.".into()),
                _ => {}
            }
        }
    }

    async fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout_secs: u64,
    ) -> Result<Value, String> {
        if !matches!(params["type"].as_str(), Some("mouseReleased" | "keyUp")) {
            gestu_tools::control::check()?;
        }
        let id = NEXT_CDP_ID.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        let frame = encode_client_ws_frame(0x1, payload.as_bytes());
        self.stream
            .write_all(&frame)
            .await
            .map_err(|e| format!("Failed sending CDP {method}: {e}"))?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err(format!(
                    "Chrome CDP {method} timed out after {timeout_secs}s."
                ));
            }
            let text = tokio::time::timeout(rem, self.read_text_message())
                .await
                .map_err(|_| format!("Chrome CDP {method} timed out after {timeout_secs}s."))??;
            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if val.get("id").and_then(|v| v.as_u64()) != Some(id) {
                // Async CDP event notification — ignore while waiting for our RPC reply.
                continue;
            }
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown CDP error");
                return Err(format!("Chrome CDP {method} failed: {msg}"));
            }
            return Ok(val.get("result").cloned().unwrap_or_else(|| json!({})));
        }
    }

    async fn eval_body(&mut self, body: &str, timeout_secs: u64) -> Result<Value, String> {
        let expression = format!("(async function() {{\n{body}\n}})()");
        let res = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": true,
                    "returnByValue": true,
                    "userGesture": true,
                }),
                timeout_secs,
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc
                .pointer("/exception/description")
                .or_else(|| exc.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("JavaScript exception");
            return Err(format!("Chrome page script error: {msg}"));
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    async fn dispatch_key_spec(&mut self, spec: &CdpKeySpec) -> Result<(), String> {
        let mut down = json!({
            "type": if spec.text.is_some() && (spec.modifiers & (1 | 2 | 4)) == 0 {
                "keyDown"
            } else {
                "rawKeyDown"
            },
            "key": spec.key,
            "modifiers": spec.modifiers,
        });
        if !spec.code.is_empty() {
            down["code"] = Value::String(spec.code.clone());
        }
        if spec.windows_vk > 0 {
            down["windowsVirtualKeyCode"] = json!(spec.windows_vk);
            down["nativeVirtualKeyCode"] = json!(spec.windows_vk);
        }
        if let Some(ref t) = spec.text
            && (spec.modifiers & (1 | 2 | 4)) == 0
        {
            down["text"] = Value::String(t.clone());
            down["unmodifiedText"] = Value::String(t.clone());
        }
        self.call("Input.dispatchKeyEvent", down, 5).await?;

        let mut up = json!({
            "type": "keyUp",
            "key": spec.key,
            "modifiers": spec.modifiers,
        });
        if !spec.code.is_empty() {
            up["code"] = Value::String(spec.code.clone());
        }
        if spec.windows_vk > 0 {
            up["windowsVirtualKeyCode"] = json!(spec.windows_vk);
            up["nativeVirtualKeyCode"] = json!(spec.windows_vk);
        }
        self.call("Input.dispatchKeyEvent", up, 5).await?;
        Ok(())
    }

    async fn wait_for_ready_state(&mut self, max_wait_ms: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(max_wait_ms);
        while tokio::time::Instant::now() < deadline {
            if let Ok(v) = self.eval_body("return document.readyState || '';", 3).await
                && matches!(v.as_str(), Some("complete" | "interactive"))
            {
                self.settle().await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    async fn settle(&mut self) {
        let _ = self.eval_body(crate::vision::SETTLE, 2).await;
    }

    async fn snapshot_with_retry(
        &mut self,
        max_text: usize,
        max_elems: usize,
        filter: Option<&str>,
        include_selectors: bool,
    ) -> Result<Value, String> {
        let script = snapshot_script(max_text, max_elems, filter, include_selectors);
        let mut last_err = String::new();
        for attempt in 0..3 {
            match self.eval_body(&script, 12).await {
                Ok(mut val) => {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("browser_engine".into(), Value::String("chrome_cdp".into()));
                    }
                    return Ok(val);
                }
                Err(e) => {
                    last_err = e;
                    if attempt < 2 {
                        tokio::time::sleep(Duration::from_millis(350)).await;
                    }
                }
            }
        }
        Err(last_err)
    }
}

async fn connect_active_tab(
    settings: &AppSettings,
    data_dir: &Path,
) -> Result<(u16, ChromeTabInfo, CdpWsClient), String> {
    let port = ensure_chrome_ready(settings, data_dir).await?;
    let tab = resolve_active_tab(port).await?;
    let ws = CdpWsClient::connect(&tab.ws_url).await?;
    gestu_tools::control::check()?;
    Ok((port, tab, ws))
}

// ---------------------------------------------------------------------------
// Public Chrome CDP implementations mirroring `BrowserDriver`
// ---------------------------------------------------------------------------

pub async fn navigate(
    settings: &AppSettings,
    data_dir: &Path,
    raw_url: &str,
    wait_ms: u64,
) -> Result<Value, String> {
    let Some(normalized) = normalize_address(raw_url) else {
        return Err(format!(
            "Blocked or invalid URL '{raw_url}' (only http/https/localhost/about:blank allowed)."
        ));
    };
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    let _ = ws.call("Page.enable", json!({}), 4).await;
    ws.call("Page.navigate", json!({ "url": normalized }), 10)
        .await?;
    ws.wait_for_ready_state(8_000).await;
    if wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    }
    ws.snapshot_with_retry(2_200, 35, None, false).await
}

pub async fn history_action(
    settings: &AppSettings,
    data_dir: &Path,
    action: &str,
    wait_ms: u64,
) -> Result<Value, String> {
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    match action {
        "reload" => {
            ws.call("Page.reload", json!({}), 10).await?;
        }
        "back" => {
            let _ = ws.eval_body("history.back(); return true;", 5).await;
        }
        "forward" => {
            let _ = ws.eval_body("history.forward(); return true;", 5).await;
        }
        other => return Err(format!("Unknown history action '{other}'")),
    }
    tokio::time::sleep(Duration::from_millis(350)).await;
    ws.wait_for_ready_state(6_000).await;
    if wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    }
    ws.snapshot_with_retry(2_200, 35, None, false).await
}

pub async fn snapshot(
    settings: &AppSettings,
    data_dir: &Path,
    max_text_chars: usize,
    max_elements: usize,
    filter: Option<String>,
    include_selectors: bool,
) -> Result<Value, String> {
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    ws.snapshot_with_retry(
        max_text_chars,
        max_elements,
        filter.as_deref(),
        include_selectors,
    )
    .await
}

pub async fn click(
    settings: &AppSettings,
    data_dir: &Path,
    index: Option<usize>,
    selector: Option<String>,
    text: Option<String>,
) -> Result<Value, String> {
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    claim_action(&mut ws, _port, &_tab, "click").await?;
    let script = click_script(index, selector.as_deref(), text.as_deref());
    match ws.eval_body(&script, 10).await {
        Ok(click_res) => {
            if click_res.get("success").and_then(|v| v.as_bool()) == Some(false) {
                return Ok(click_res);
            }
            let navigating = click_res
                .get("navigating")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !navigating && gestu_tools::browser::direct_label_click() {
                return Ok(click_res);
            }
            if navigating {
                tokio::time::sleep(Duration::from_millis(350)).await;
                ws.wait_for_ready_state(6_000).await;
            } else {
                ws.settle().await;
            }
            let summary = format!(
                "{} \"{}\"",
                click_res
                    .get("clicked_tag")
                    .and_then(|v| v.as_str())
                    .unwrap_or("element"),
                click_res
                    .get("clicked_text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            );
            match ws.snapshot_with_retry(2_200, 35, None, false).await {
                Ok(mut s) => {
                    if let Some(obj) = s.as_object_mut() {
                        obj.insert("clicked".into(), Value::String(summary));
                    }
                    Ok(s)
                }
                Err(_) => Ok(click_res),
            }
        }
        Err(_) => {
            // Lost acknowledgment. Observe the same target without resending input.
            ws.wait_for_ready_state(1_200).await;
            let mut result = ws
                .snapshot_with_retry(2_200, 35, None, false)
                .await
                .unwrap_or_else(|_| json!({}));
            result["success"] = json!(false);
            result["error"] = json!("Click outcome unknown. Inspect before repeating.");
            Ok(result)
        }
    }
}

pub async fn hover(settings: &AppSettings, data_dir: &Path, script: &str) -> Result<Value, String> {
    let (port, tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    claim_action(&mut ws, port, &tab, "hover").await?;
    let point = ws.eval_body(script, 10).await?;
    let params = crate::browser_pane::hover_params(&point)?;
    gestu_tools::control::check()?;
    ws.call("Input.dispatchMouseEvent", params, 5).await?;
    Ok(json!({"success":true,"hovered":true}))
}

pub async fn click_at(
    settings: &AppSettings,
    data_dir: &Path,
    action: BrowserPointerAction,
) -> Result<Value, String> {
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    let view = crate::vision::View::new(
        format!("cdp:{_port}:{}", _tab.id),
        ws.eval_body(crate::vision::VIEW, 3).await?,
    )?;
    let (mut css_x, mut css_y, drag_end) = view.coords(&action)?;
    if let Some((lock, params)) = view.motion(&action, css_x, css_y)? {
        let image = ws.call("Page.captureScreenshot", params, 3).await?;
        let state = ws.eval_body(crate::vision::VIEW, 2).await?;
        (css_x, css_y) = view.locate(&lock, &image, &state)?;
    }

    let button = match action.button.as_str() {
        "right" => "right",
        "middle" => "middle",
        _ => "left",
    };
    let button_mask: i32 = match button {
        "right" => 2,
        "middle" => 4,
        _ => 1,
    };

    ws.call(
        "Input.dispatchMouseEvent",
        json!({
            "type": "mouseMoved",
            "x": css_x,
            "y": css_y,
            "buttons": 0,
            "pointerType": "mouse",
        }),
        5,
    )
    .await?;

    if let Some((end_css_x, end_css_y)) = drag_end {
        ws.call(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mousePressed",
                "x": css_x,
                "y": css_y,
                "button": button,
                "buttons": button_mask,
                "clickCount": 1,
                "pointerType": "mouse",
            }),
            5,
        )
        .await?;
        const DRAG_STEPS: usize = 10;
        for step in 1..=DRAG_STEPS {
            if let Err(e) = gestu_tools::control::check() {
                let _=ws.call("Input.dispatchMouseEvent",json!({"type":"mouseReleased","x":css_x,"y":css_y,"button":button,"buttons":0,"clickCount":1}),2).await;
                return Err(e);
            }
            let t = (step as f64) / (DRAG_STEPS as f64);
            let mx = css_x + (end_css_x - css_x) * t;
            let my = css_y + (end_css_y - css_y) * t;
            ws.call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseMoved",
                    "x": mx,
                    "y": my,
                    "button": button,
                    "buttons": button_mask,
                    "pointerType": "mouse",
                }),
                5,
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        ws.call(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseReleased",
                "x": end_css_x,
                "y": end_css_y,
                "button": button,
                "buttons": 0,
                "clickCount": 1,
                "pointerType": "mouse",
            }),
            5,
        )
        .await?;
    } else if !action.hover_only {
        let clicks = if action.double { 2 } else { 1 };
        for click_count in 1..=clicks {
            ws.call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mousePressed",
                    "x": css_x,
                    "y": css_y,
                    "button": button,
                    "buttons": button_mask,
                    "clickCount": click_count,
                    "pointerType": "mouse",
                }),
                5,
            )
            .await?;
            ws.call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": css_x,
                    "y": css_y,
                    "button": button,
                    "buttons": 0,
                    "clickCount": click_count,
                    "pointerType": "mouse",
                }),
                5,
            )
            .await?;
        }
    }

    ws.settle().await;

    let probe = ws
        .eval_body(
            &format!(
                "var el = document.elementFromPoint({css_x}, {css_y}); \
                 var sel = window.getSelection ? String(window.getSelection() || '').trim().slice(0, 1200) : ''; \
                 return {{ tag: el ? el.tagName.toLowerCase() : null, selected_text: sel }};"
            ),
            4,
        )
        .await
        .ok();
    let tag = probe
        .as_ref()
        .and_then(|v| v.get("tag"))
        .and_then(|v| v.as_str())
        .unwrap_or("element")
        .to_string();
    let selected_text = probe
        .as_ref()
        .and_then(|v| v.get("selected_text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let kind = if drag_end.is_some() {
        "drag"
    } else if action.hover_only {
        "hover"
    } else if action.double {
        "double_click"
    } else if button == "right" {
        "right_click"
    } else {
        "click"
    };

    let mut out = match ws.snapshot_with_retry(1_800, 30, None, false).await {
        Ok(s) => s,
        Err(_) => json!({ "success": true }),
    };
    if let Some(obj) = out.as_object_mut() {
        obj.insert("browser_engine".into(), Value::String("chrome_cdp".into()));
        obj.insert("input_method".into(), Value::String("chrome_cdp".into()));
        obj.insert("delivery".into(), json!("dispatched"));
        obj.insert("verification".into(), json!("unknown"));
        obj.insert("pointer_action".into(), Value::String(kind.into()));
        obj.insert("css_x".into(), json!(css_x.round() as i64));
        obj.insert("css_y".into(), json!(css_y.round() as i64));
        obj.insert("target_tag".into(), Value::String(tag));
        if let Some((ex, ey)) = drag_end {
            obj.insert("end_css_x".into(), json!(ex.round() as i64));
            obj.insert("end_css_y".into(), json!(ey.round() as i64));
        }
        if !selected_text.is_empty() {
            obj.insert("selected_text".into(), Value::String(selected_text));
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub async fn prepare_input(settings: &AppSettings, data_dir: &Path) -> Result<Value, String> {
    let (port, tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    crate::vision::View::new(
        format!("cdp:{port}:{}", tab.id),
        ws.eval_body(crate::vision::VIEW, 3).await?,
    )?
    .bind()?;
    Ok(json!({}))
}

async fn claim_action(
    ws: &mut CdpWsClient,
    port: u16,
    tab: &ChromeTabInfo,
    action: &str,
) -> Result<(), String> {
    let view = crate::vision::View::new(
        format!("cdp:{port}:{}", tab.id),
        ws.eval_body(crate::vision::VIEW, 3).await?,
    )?;
    view.claim_action(action)
}

pub async fn type_text(
    settings: &AppSettings,
    data_dir: &Path,
    index: Option<usize>,
    selector: Option<String>,
    label: Option<String>,
    text: Option<String>,
    clear: bool,
    submit: bool,
    press_key: Option<String>,
) -> Result<Value, String> {
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    claim_action(&mut ws, _port, &_tab, "type_text").await?;
    if press_key
        .as_deref()
        .is_some_and(|s| parse_cdp_key_spec(s).is_none())
    {
        return Err("Unsupported shortcut".into());
    }
    let has_target = index.is_some() || selector.is_some() || label.is_some();

    if has_target {
        let script = type_script(
            index,
            selector.as_deref(),
            label.as_deref(),
            text.as_deref(),
            clear,
            submit,
            None,
        );
        let res = ws.eval_body(&script, 10).await?;
        if res.get("success").and_then(|v| v.as_bool()) == Some(false) {
            return Ok(res);
        }
    } else if let Some(ref txt) = text
        && !txt.is_empty()
    {
        if clear && let Some(spec) = parse_cdp_key_spec("Ctrl+A") {
            ws.dispatch_key_spec(&spec).await?;
            if let Some(bs) = parse_cdp_key_spec("Backspace") {
                ws.dispatch_key_spec(&bs).await?;
            }
        }
        ws.call("Input.insertText", json!({ "text": txt }), 5)
            .await?;
    }

    let key_to_send = press_key.as_deref().or(if submit && !has_target {
        Some("Enter")
    } else {
        None
    });
    if let Some(key_name) = key_to_send
        && let Some(spec) = parse_cdp_key_spec(key_name)
    {
        ws.dispatch_key_spec(&spec).await?;
    }

    ws.settle().await;
    let mut snap = ws.snapshot_with_retry(2_000, 35, None, false).await?;
    if let Some(obj) = snap.as_object_mut() {
        obj.insert("input_method".into(), Value::String("chrome_cdp".into()));
        if let Some(k) = key_to_send {
            obj.insert("pressed_key".into(), Value::String(k.to_string()));
        }
    }
    Ok(snap)
}

pub async fn scroll(
    settings: &AppSettings,
    data_dir: &Path,
    direction: String,
    amount: i32,
    index: Option<usize>,
    selector: Option<String>,
) -> Result<Value, String> {
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    claim_action(&mut ws, _port, &_tab, "scroll").await?;
    let _ = ws
        .eval_body(
            &scroll_script(&direction, amount, index, selector.as_deref()),
            10,
        )
        .await?;
    ws.settle().await;
    let mut snap = ws.snapshot_with_retry(2_000, 35, None, false).await?;
    if let Some(obj) = snap.as_object_mut() {
        obj.insert("scrolled".into(), Value::String(direction));
    }
    Ok(snap)
}

pub async fn eval_js(
    settings: &AppSettings,
    data_dir: &Path,
    expression: String,
) -> Result<Value, String> {
    let (_port, _tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    let mut res = ws.eval_body(&eval_user_script(&expression), 15).await?;
    if let Some(obj) = res.as_object_mut() {
        obj.insert("browser_engine".into(), Value::String("chrome_cdp".into()));
    }
    Ok(res)
}

pub async fn screenshot_with_options(
    settings: &AppSettings,
    data_dir: &Path,
    out_dir: PathBuf,
    region: Option<gestu_tools::browser::BrowserScreenshotRegion>,
    grid_overlay: bool,
) -> Result<Value, String> {
    let (port, tab, mut ws) = connect_active_tab(settings, data_dir).await?;
    let view = crate::vision::View::new(
        format!("cdp:{port}:{}", tab.id),
        ws.eval_body(crate::vision::VIEW, 3).await?,
    )?;
    let plan = view.plan(region.as_ref(), settings.vision_overview_spec())?;
    if let Some(mut out) = view.crop(&plan, grid_overlay, &out_dir, "chrome_cdp")? {
        out["tab_id"] = json!(tab.id);
        return Ok(out);
    }
    let url = tab.ws_url.clone();
    let params = plan.params.clone();
    let hot = view.watch(&plan.params, move || {
        let (url, params) = (url.clone(), params.clone());
        async move {
            let mut ws = CdpWsClient::connect(&url).await?;
            let state = ws.eval_body(crate::vision::VIEW, 2).await?;
            if state["private"] == true || state["visible"] != true {
                return Err("Tab paused".into());
            }
            let shot = ws.call("Page.captureScreenshot", params, 2).await?;
            Ok((state, shot))
        }
    });
    let data = match hot {
        Some(data) => data,
        None => {
            ws.call("Page.captureScreenshot", plan.params.clone(), 8)
                .await?
        }
    };
    if !view.same(&ws.eval_body(crate::vision::VIEW, 3).await?) {
        return Err("Document changed during capture".into());
    }
    let mut out = view.finish(plan, grid_overlay, &out_dir, "chrome_cdp", data)?;
    out["tab_id"] = json!(tab.id);
    Ok(out)
}

pub async fn manage_tabs(
    settings: &AppSettings,
    data_dir: &Path,
    action: &str,
    url: Option<String>,
    tab_id: Option<String>,
    index: Option<usize>,
) -> Result<Value, String> {
    let port = ensure_chrome_ready(settings, data_dir).await?;
    let client = cdp_http_client();
    let tabs = list_page_tabs(&client, port).await?;

    let resolve_target = |tabs: &[ChromeTabInfo]| -> Option<ChromeTabInfo> {
        if let Some(ref tid) = tab_id {
            return tabs.iter().find(|t| t.id == *tid).cloned();
        }
        if let Some(idx) = index {
            return idx.checked_sub(1).and_then(|i| tabs.get(i)).cloned();
        }
        let cur = active_target_slot().lock().ok().and_then(|g| g.clone());
        cur.and_then(|id| tabs.iter().find(|t| t.id == id).cloned())
            .or_else(|| tabs.first().cloned())
    };

    match action {
        "new" => {
            let target_url = match url.as_deref() {
                Some(raw) => normalize_address(raw)
                    .ok_or_else(|| format!("Blocked or invalid URL '{raw}'"))?,
                None => "about:blank".to_string(),
            };
            let created = open_new_tab(&client, port, &target_url).await?;
            let _ = client
                .get(format!(
                    "http://127.0.0.1:{port}/json/activate/{}",
                    created.id
                ))
                .send()
                .await;
            let refreshed = list_page_tabs(&client, port).await.unwrap_or_default();
            Ok(json!({
                "success": true,
                "browser_engine": "chrome_cdp",
                "action": "new",
                "active_tab_id": created.id,
                "url": created.url,
                "tab_count": refreshed.len(),
                "tabs": format_tab_list(&refreshed, Some(&created.id)),
            }))
        }
        "switch" => {
            let target = resolve_target(&tabs)
                .ok_or_else(|| "No matching Chrome tab found to switch to.".to_string())?;
            let _ = client
                .get(format!(
                    "http://127.0.0.1:{port}/json/activate/{}",
                    target.id
                ))
                .send()
                .await;
            if let Ok(mut g) = active_target_slot().lock() {
                *g = Some(target.id.clone());
            }
            Ok(json!({
                "success": true,
                "browser_engine": "chrome_cdp",
                "action": "switch",
                "active_tab_id": target.id,
                "title": target.title,
                "url": target.url,
                "tabs": format_tab_list(&tabs, Some(&target.id)),
            }))
        }
        "close" => {
            let target = resolve_target(&tabs)
                .ok_or_else(|| "No matching Chrome tab found to close.".to_string())?;
            let _ = client
                .get(format!("http://127.0.0.1:{port}/json/close/{}", target.id))
                .send()
                .await;
            if let Ok(mut g) = active_target_slot().lock()
                && g.as_deref() == Some(target.id.as_str())
            {
                *g = None;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            let refreshed = list_page_tabs(&client, port).await.unwrap_or_default();
            let next_active = refreshed.first().map(|t| t.id.clone());
            if let Ok(mut g) = active_target_slot().lock()
                && g.is_none()
            {
                *g = next_active.clone();
            }
            Ok(json!({
                "success": true,
                "browser_engine": "chrome_cdp",
                "action": "close",
                "closed_tab_id": target.id,
                "tab_count": refreshed.len(),
                "tabs": format_tab_list(&refreshed, next_active.as_deref()),
            }))
        }
        _ => {
            let active = active_target_slot()
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .or_else(|| tabs.first().map(|t| t.id.clone()));
            Ok(json!({
                "success": true,
                "browser_engine": "chrome_cdp",
                "action": "list",
                "tab_count": tabs.len(),
                "active_tab_id": active,
                "tabs": format_tab_list(&tabs, active.as_deref()),
            }))
        }
    }
}

fn format_tab_list(tabs: &[ChromeTabInfo], active_id: Option<&str>) -> Vec<Value> {
    tabs.iter()
        .enumerate()
        .map(|(i, t)| {
            json!({
                "index": i + 1,
                "id": t.id,
                "title": t.title,
                "url": t.url,
                "active": active_id == Some(t.id.as_str()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn validates_loopback_only_ws_urls() {
        let (h, p, path) =
            validate_loopback_ws_url("ws://127.0.0.1:9222/devtools/page/ABC123").unwrap();
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 9222);
        assert_eq!(path, "/devtools/page/ABC123");
        assert!(validate_loopback_ws_url("ws://localhost:9222/devtools/page/1").is_ok());
        assert!(validate_loopback_ws_url("ws://192.168.1.5:9222/devtools/page/1").is_err());
        assert!(validate_loopback_ws_url("wss://127.0.0.1:9222/devtools/page/1").is_err());
    }

    fn make_server_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0F));
        let len = payload.len();
        if len <= 125 {
            out.push(len as u8);
        } else if len <= 65_535 {
            out.push(126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    #[tokio::test]
    async fn cdp_ws_client_round_trips_rpc_and_skips_async_events_and_handles_fragments() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = vec![0u8; 2048];
            let n = sock.read(&mut req_buf).await.unwrap();
            let req_str = String::from_utf8_lossy(&req_buf[..n]);
            assert!(req_str.starts_with("GET /devtools/page/TEST HTTP/1.1"));
            let resp = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n";
            sock.write_all(resp.as_bytes()).await.unwrap();

            // Read the masked client RPC frame
            let mut hdr = [0u8; 2];
            sock.read_exact(&mut hdr).await.unwrap();
            let masked = (hdr[1] & 0x80) != 0;
            assert!(masked);
            let len = (hdr[1] & 0x7F) as usize;
            let len = if len == 126 {
                let mut e = [0u8; 2];
                sock.read_exact(&mut e).await.unwrap();
                u16::from_be_bytes(e) as usize
            } else {
                len
            };
            let mut mask = [0u8; 4];
            sock.read_exact(&mut mask).await.unwrap();
            let mut payload = vec![0u8; len];
            sock.read_exact(&mut payload).await.unwrap();
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
            let rpc: Value = serde_json::from_slice(&payload).unwrap();
            let id = rpc["id"].as_u64().unwrap();
            assert_eq!(rpc["method"], "Runtime.evaluate");

            // 1. Send an unsolicited CDP event (must be skipped cleanly)
            let ev = json!({ "method": "Page.loadEventFired", "params": { "timestamp": 1.0 } })
                .to_string();
            sock.write_all(&make_server_frame(true, 0x1, ev.as_bytes()))
                .await
                .unwrap();

            // 2. Send our RPC reply split across TWO fragmented WebSocket frames!
            let reply = json!({ "id": id, "result": { "result": { "value": { "ok": true, "answer": 42 } } } }).to_string();
            let mid = reply.len() / 2;
            sock.write_all(&make_server_frame(false, 0x1, &reply.as_bytes()[..mid]))
                .await
                .unwrap();
            sock.write_all(&make_server_frame(true, 0x0, &reply.as_bytes()[mid..]))
                .await
                .unwrap();
        });

        let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/TEST");
        let mut client = CdpWsClient::connect(&ws_url).await.unwrap();
        let val = client
            .eval_body("return { ok: true, answer: 42 };", 5)
            .await
            .unwrap();
        assert_eq!(val["ok"], true);
        assert_eq!(val["answer"], 42);
        server.await.unwrap();
    }
}
