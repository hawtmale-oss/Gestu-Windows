//! Built-in browser pane (S4): a singleton WebView2 over the Projects
//! screen's Browser view, with a Design Mode element picker.
//!
//! PARALLEL IMPLEMENTATION (not extraction): `inline_widget.rs` is a
//! multi-window host (page map, per-key heights, MAX_LIVE eviction);
//! extracting a shared core would mean editing that file's behaviour
//! surface, which S4 forbids. The pane therefore mirrors its proven
//! mechanics — owned borderless tao window over a GPUI rect
//! (`with_owner_window`), canvas `report()` in physical px + clip rect,
//! `SetWindowRgn` clipping, 33ms owner-follow poll, `SW_SHOWNOACTIVATE`,
//! token-authenticated JS->Rust IPC, one host thread with its own tao
//! event loop, `end_frame(covered)` flush — with the inverted
//! navigation policy and singleton state the browser needs.
//!
//! Differences from inline widgets: ONE persistent WebView (never
//! evicted), its own WebView2 user-data dir (`<data_dir>/browser-webview2`,
//! never shared with widgets), http/https navigation allowed,
//! new-window requests load in-pane, downloads denied (v1), and an
//! always-installed-but-inert picker script armed from the host.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use crate::turn_runtime::{lock_recover};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, Pixels, Window};
use tokio::sync::oneshot;

use crate::state::UiNotification;

/// Start page for a project with no stored browser URL (DuckDuckGo,
/// matching the `web_search` tool precedent).
pub const DEFAULT_START_URL: &str = "https://duckduckgo.com";

/// How often the host re-checks the main window's position while shown.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(33);

const PICK_SELECTOR_MAX: usize = 300;
const PICK_HTML_MAX: usize = 500;
const PICK_TEXT_MAX: usize = 200;

// --- Pure URL policy (unit-tested; no WebView2 involved) --------------------

fn scheme_of(url: &str) -> Option<&str> {
    let (scheme, _) = url.split_once(':')?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(scheme)
}

/// Host part of an absolute http(s) URL: after `://`, before `/ ? #`,
/// with userinfo stripped. `None` when there is no `://`.
fn http_host(url: &str) -> Option<&str> {
    let after = url.split_once("://")?.1;
    let hostport = after
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let hostport = hostport.rsplit('@').next().unwrap_or(hostport);
    // Strip a trailing :port (but keep bracketed IPv6 literals whole).
    let host = if hostport.starts_with('[') {
        hostport
            .split(']')
            .next()
            .map(|h| &h[1..])
            .unwrap_or(hostport)
    } else {
        hostport.split(':').next().unwrap_or(hostport)
    };
    if host.is_empty() { None } else { Some(host) }
}

/// Navigation allowlist for page-initiated loads (link clicks, redirects,
/// `window.open` targets): http/https with a host, plus `about:blank`
/// only (the webview never needs any other about: page). Everything else —
/// `file:`, `javascript:`, `data:`, `vbscript:`, `blob:`, whitespace or
/// control characters anywhere — is denied. This is the local
/// equivalent of `gestu_tools::common::validate_open_url` semantics
/// (http/https + host), widened with `about:` and hardened against
/// embedded whitespace; kept local so the predicate stays pure and
/// unit-testable without a URL-crate dependency.
pub fn is_allowed_navigation(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty()
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some(scheme) = scheme_of(url) else {
        return false;
    };
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => http_host(url).is_some(),
        "about" => url
            .split_once(':')
            .is_some_and(|(_, rest)| rest.eq_ignore_ascii_case("blank")),
        _ => false,
    }
}

/// Known ad, pop-up, pop-under, and tracker hosts blocked by Gestu Browser's
/// built-in pop-up & ad blocker (matched by exact host or subdomain suffix).
const BLOCKED_AD_POPUP_DOMAINS: &[&str] = &[
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "adservice.google.com",
    "googletagservices.com",
    "2mdn.net",
    "popads.net",
    "popcash.net",
    "propellerads.com",
    "adsterra.com",
    "exoclick.com",
    "juicyads.com",
    "clickadu.com",
    "hilltopads.net",
    "trafficjunky.net",
    "taboola.com",
    "outbrain.com",
    "criteo.com",
    "criteo.net",
    "adnxs.com",
    "amazon-adsystem.com",
    "rubiconproject.com",
    "pubmatic.com",
    "openx.net",
    "scorecardresearch.com",
    "quantserve.com",
    "zedo.com",
    "revcontent.com",
    "mgid.com",
    "smartadserver.com",
    "casalemedia.com",
    "bidswitch.net",
    "adform.net",
    "adsrvr.org",
    "moatads.com",
    "sharethrough.com",
    "media.net",
];

/// Returns `true` when `url` targets a known ad/pop-up/tracker domain or an
/// outbound affiliate clickout redirector (`/out/`, `/out2/`, `/clickout/`,
/// `/adclick/`, `/pagead/`, `/aclk`). Loopback dev hosts (`localhost`,
/// `127.0.0.1`, `[::1]`) are never blocked.
pub fn is_blocked_ad_or_popup_url(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(host) = http_host(trimmed) else {
        return false;
    };
    if is_loopback_host(host) {
        return false;
    }
    let host_lc = host.to_ascii_lowercase();
    for domain in BLOCKED_AD_POPUP_DOMAINS {
        if host_lc == *domain
            || (host_lc.len() > domain.len()
                && host_lc.ends_with(domain)
                && host_lc.as_bytes()[host_lc.len() - domain.len() - 1] == b'.')
        {
            return true;
        }
    }
    if let Some((_, after_scheme)) = trimmed.split_once("://")
        && let Some(slash_idx) = after_scheme.find('/')
    {
        let path_lc = after_scheme[slash_idx..].to_ascii_lowercase();
        let path_only = path_lc.split(['?', '#']).next().unwrap_or(&path_lc);
        if path_only.starts_with("/out/")
            || path_only.starts_with("/out2/")
            || path_only.starts_with("/clickout/")
            || path_only.starts_with("/adclick")
            || path_only.starts_with("/pagead/")
            || path_only == "/aclk"
            || path_only.starts_with("/aclk/")
        {
            return true;
        }
    }
    false
}

fn is_hostlike(segment: &str) -> bool {
    // Segment is the text before the first '/', '?' or '#'.
    let hostport = segment
        .rsplit('@')
        .next()
        .unwrap_or(segment);
    let host = if hostport.starts_with('[') {
        match hostport.split(']').next() {
            Some(h) if h.len() > 1 => &h[1..],
            _ => return false,
        }
    } else {
        match hostport.split_once(':') {
            Some((h, port)) => {
                if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                    return false;
                }
                h
            }
            None => hostport,
        }
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.contains('.')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '%'))
}

/// Percent-encode a search query (form style: space -> '+').
fn encode_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn search_url(q: &str) -> String {
    format!("https://duckduckgo.com/?q={}", encode_query(q))
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    bare == "localhost"
        || bare.ends_with(".localhost")
        || bare == "127.0.0.1"
        || bare == "::1"
        || bare == "0.0.0.0"
}

fn default_scheme_for_host(host: &str) -> &'static str {
    if is_loopback_host(host) {
        "http"
    } else {
        "https"
    }
}

/// Normalize address-bar text into a navigable URL, or `None` when the
/// text names a forbidden scheme or is empty (the UI treats `None` as
/// "do nothing"). Bare hosts gain `https://` (or `http://` for
/// `localhost` / `127.0.0.1` / `[::1]` so local dev servers work
/// out of the box), whitespace-bearing or non-host text becomes a
/// DuckDuckGo search, and only `about:blank` survives the `about:`
/// family here (in-page navigation follows [`is_allowed_navigation`] instead).
pub fn normalize_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return Some(search_url(trimmed));
    }
    if !trimmed.contains("://")
        && scheme_of(trimmed).is_some()
        && let Some((before, after)) = trimmed.split_once(':')
    {
        // Scheme without "//" (javascript:, data:, file:, mailto:, …)
        // unless it is host:port form (localhost:3000, example.com:8080).
        let portish = after
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if is_hostlike(before)
            && !portish.is_empty()
            && portish.chars().all(|c| c.is_ascii_digit())
        {
            let scheme = default_scheme_for_host(before);
            let url = format!("{scheme}://{trimmed}");
            return is_allowed_navigation(&url).then_some(url);
        }
        let scheme = before.to_ascii_lowercase();
        if scheme == "about" {
            let rest = after.to_ascii_lowercase();
            return (rest == "blank").then(|| "about:blank".to_string());
        }
        return None;
    }
    if trimmed.contains("://") {
        let scheme = scheme_of(trimmed)?.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https") {
            return None;
        }
        return is_allowed_navigation(trimmed).then(|| trimmed.to_string());
    }
    let first_segment = trimmed
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(trimmed);
    if is_hostlike(first_segment) {
        let host_only = first_segment.split(':').next().unwrap_or(first_segment);
        let scheme = default_scheme_for_host(host_only);
        let url = format!("{scheme}://{trimmed}");
        return is_allowed_navigation(&url).then_some(url);
    }
    Some(search_url(trimmed))
}

// --- Pure history (host-side stacks; unit-tested) ---------------------------

/// Back/forward stacks. `commit` is the single mutation entry point:
/// explicit navigations commit on accept, in-page loads commit on
/// page-load-finished; a commit matching the back/forward top replays
/// that stack move instead of pushing a duplicate entry.
#[derive(Debug, Default)]
pub struct History {
    pub current: Option<String>,
    pub back: Vec<String>,
    pub forward: Vec<String>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    #[allow(dead_code)]
    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn commit(&mut self, url: &str) {
        if self.current.as_deref() == Some(url) {
            return;
        }
        if self.back.last().is_some_and(|u| u == url) {
            self.apply_back();
            return;
        }
        if self.forward.last().is_some_and(|u| u == url) {
            self.apply_forward();
            return;
        }
        if let Some(cur) = self.current.take() {
            self.back.push(cur);
        }
        self.forward.clear();
        self.current = Some(url.to_string());
    }

    /// Move to the previous entry (stacks only; the caller drives the
    /// webview). Returns the new current URL.
    pub fn apply_back(&mut self) -> Option<String> {
        let prev = self.back.pop()?;
        if let Some(cur) = self.current.take() {
            self.forward.push(cur);
        }
        self.current = Some(prev);
        self.current.clone()
    }

    pub fn apply_forward(&mut self) -> Option<String> {
        let next = self.forward.pop()?;
        if let Some(cur) = self.current.take() {
            self.back.push(cur);
        }
        self.current = Some(next);
        self.current.clone()
    }
}

// --- Design Mode pick payload (pure) -----------------------------------------

/// Char-safe truncation: at most `max` chars plus a trailing `…` when cut.
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('\u{2026}');
    out
}

/// One picked element, as posted by the in-page picker script.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserPick {
    pub selector: String,
    pub outer_html: String,
    pub text: String,
    pub rect: Option<(i32, i32, i32, i32)>,
}

/// Parse the JSON payload the picker posts (`{selector, outerHTML,
/// text, rect:{x,y,width,height}}`), truncating each text field to its
/// char-safe bound. `None` for malformed JSON or an empty selector.
pub fn parse_pick(payload: &str) -> Option<BrowserPick> {
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    let selector = v.get("selector")?.as_str()?.trim();
    if selector.is_empty() {
        return None;
    }
    let rect = v.get("rect").and_then(|r| {
        let r = r.as_object()?;
        Some((
            r.get("x")?.as_i64()? as i32,
            r.get("y")?.as_i64()? as i32,
            r.get("width")?.as_i64()? as i32,
            r.get("height")?.as_i64()? as i32,
        ))
    });
    Some(BrowserPick {
        selector: truncate_chars(selector, PICK_SELECTOR_MAX),
        outer_html: truncate_chars(
            v.get("outerHTML").and_then(|h| h.as_str()).unwrap_or(""),
            PICK_HTML_MAX,
        ),
        text: truncate_chars(
            v.get("text").and_then(|t| t.as_str()).unwrap_or("").trim(),
            PICK_TEXT_MAX,
        ),
        rect,
    })
}

/// Prompt text for a pick (layman first line): replaces nothing when
/// the prompt is empty; appends with a blank line when the user has
/// already typed something, so a pick never eats their words.
pub fn format_pick_prompt(existing: &str, pick: &BrowserPick) -> String {
    let mut block = format!("Selected element: {}", pick.selector);
    let html = pick.outer_html.trim();
    if !html.is_empty() {
        block.push('\n');
        block.push_str(html);
    }
    let text = pick.text.trim();
    if !text.is_empty() {
        block.push('\n');
        block.push_str(text);
    }
    if existing.trim().is_empty() {
        block
    } else {
        format!("{}\n\n{}", existing.trim_end(), block)
    }
}

// --- Pop-out geometry (S4b, pure) --------------------------------------------

/// Which way the pop-out state moves (the host-side state machine).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopCmd {
    PopOut,
    Dock,
}

/// Pure pop/dock transition: PopOut always lands popped, Dock always
/// lands docked (idempotence is the caller's `next == current` check).
pub fn next_popped(_current: bool, cmd: PopCmd) -> bool {
    matches!(cmd, PopCmd::PopOut)
}

/// Pure Win32 ownership rule: docked borderless overlays must be owned by the
/// main Gestu Desktop window so they stay above the Projects canvas, whereas
/// popped-out/detached `Gestu Browser` windows must be UNOWNED (`GWLP_HWNDPARENT = 0`)
/// so Windows never locks the browser on top of the chat window.
pub fn should_attach_owner(popped: bool) -> bool {
    !popped
}

/// Only docked visible panes need the 33ms owner-follow position poll. Popped
/// windows are independent OS windows and must neither vanish when the chat
/// window minimizes nor jump back over top of the chat window when it restores.
pub fn should_poll_owner(visible: bool, popped: bool) -> bool {
    visible && !popped
}

/// Pop-out window geometry from the pane's last known SCREEN origin
/// (owner client origin + pane rect, physical px) and pane size:
/// offset (+48, +48), size clamped to at least 640x480, then shifted
/// back on-screen against the primary work-area approximation
/// (1920x1080) when the right/bottom edge would overflow. A negative
/// origin (secondary monitor to the left) passes the offset untouched
/// — only right/bottom overflow clamps, so multi-monitor layouts
/// never snap back to the primary screen. Pure; saturating adds keep
/// absurd inputs from overflowing.
pub fn pop_geometry(screen_pane: (i32, i32), size: (i32, i32)) -> ((i32, i32), (u32, u32)) {
    pop_geometry_in_work_area(screen_pane, size, 1920, 1080)
}

pub fn pop_geometry_in_work_area(
    screen_pane: (i32, i32),
    size: (i32, i32),
    work_w: i32,
    work_h: i32,
) -> ((i32, i32), (u32, u32)) {
    let w = size.0.max(640);
    let h = size.1.max(480);
    let mut x = screen_pane.0.saturating_add(48);
    let mut y = screen_pane.1.saturating_add(48);
    if work_w > 0 && x.saturating_add(w) > work_w {
        x = (work_w - w - 16).max(0);
    }
    if work_h > 0 && y.saturating_add(h) > work_h {
        y = (work_h - h - 16).max(0);
    }
    ((x, y), (w as u32, h as u32))
}

fn primary_work_area() -> (i32, i32) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SystemParametersInfoW,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    unsafe {
        let mut rect = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rect as *mut RECT as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            return (rect.right - rect.left, rect.bottom - rect.top);
        }
        let w = GetSystemMetrics(SM_CXSCREEN).max(1280);
        let h = GetSystemMetrics(SM_CYSCREEN).max(720);
        (w, h)
    }
}

// --- Host plumbing (GPUI thread side) ----------------------------------------

/// Where the pane should be, physical px relative to the owner's client area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub owner: isize,
    pub rect: [i32; 4],
    pub clip: [i32; 4],
}

#[derive(Debug)]
enum HostCmd {
    Frame(Option<Placement>),
    /// Explicit hide (S4 fix): does not rely on empty-frame inference.
    Hide,
    Navigate(String),
    Back,
    Forward,
    Reload,
    SetDesignMode(bool),
    FocusParent,
    PageLoaded(String),
    /// S4b: undock into a decorated, user-owned window.
    PopOut,
    /// S4b: re-dock into the GPUI pane (decorations off; the next
    /// `Frame(Some)` re-places geometry + region via `place()`).
    Dock,
    /// Divider drag in progress: hide the native window WITHOUT
    /// touching the GPUI-side suppression latch, so pointer moves
    /// keep reaching GPUI; shadow rect/clip keep tracking underneath
    /// and `false` re-places/shows at the new width on release.
    DragHide(bool),
    /// Ensure a live built-in browser window exists (using popped-out
    /// standalone geometry if Projects->Browser isn't open), optionally
    /// navigate to `url`, and notify `load_tx` once page load finishes.
    AgentEnsureOpen {
        url: Option<String>,
        load_tx: Option<oneshot::Sender<String>>,
        /// When `true` (agent tool calls), open newly shown windows directly
        /// behind the chat window so autonomous browsing never pops over chat.
        behind_owner: bool,
    },
    /// Execute a history navigation (`back`/`forward`/`reload`) and notify `load_tx`.
    AgentHistory {
        action: String,
        load_tx: oneshot::Sender<String>,
    },
    /// Register a one-shot waiter to be notified on the next `PageLoaded` event (used before
    /// `browser_click` / `browser_type(submit=true)` so full page loads are awaited cleanly).
    RegisterLoadWaiter(oneshot::Sender<String>),
    /// Execute an async JS snippet inside the active WebView2 and post the
    /// result back to `PENDING_RPC[req_id]` over the token-authenticated IPC bridge.
    EvalRpc {
        req_id: String,
        script: String,
    },
    /// Capture the live WebView2 HWND into a JPEG inside `out_dir`.
    CaptureScreenshot {
        out_dir: PathBuf,
        reply_tx: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// Invoke a Chromium DevTools Protocol method directly on the active WebView2 instance
    /// (`Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`, `Input.insertText`,
    /// `Page.captureScreenshot`) without touching the user's OS mouse cursor or keyboard focus.
    CdpCall {
        method: String,
        params_json: String,
        reply_tx: oneshot::Sender<Result<String, String>>,
    },
}

static FRAME: Mutex<Option<Placement>> = Mutex::new(None);
static LAST_SENT: Mutex<Option<Placement>> = Mutex::new(None);
static HOST: OnceLock<Mutex<Option<tao::event_loop::EventLoopProxy<HostCmd>>>> =
    OnceLock::new();
static UI_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<UiNotification>> = OnceLock::new();
static DATA_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
static TOKEN: OnceLock<String> = OnceLock::new();
static HISTORY: OnceLock<Arc<Mutex<History>>> = OnceLock::new();
static CURRENT_URL: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
static DESIGN_MODE: AtomicBool = AtomicBool::new(false);
static OWNER_HWND: AtomicIsize = AtomicIsize::new(0);
/// Set while the user or agent explicitly opened the popped-out `Gestu Browser`
/// window (e.g. from Chat or `browser_navigate`), preventing `shell.rs` from
/// immediately hiding it because Projects' docked Browser toggle is off.
static AGENT_ACTIVE: AtomicBool = AtomicBool::new(false);
static BLOCKED_POPUPS: AtomicU64 = AtomicU64::new(0);
static PENDING_RPC: OnceLock<
    Mutex<HashMap<String, oneshot::Sender<Result<serde_json::Value, String>>>>,
> = OnceLock::new();

fn pending_rpc() -> &'static Mutex<HashMap<String, oneshot::Sender<Result<serde_json::Value, String>>>> {
    PENDING_RPC.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Records the main Gestu Desktop HWND so standalone/agent browser pop-outs
/// know their owner window even before the user visits Projects.
pub fn record_owner(window: &Window) {
    if let Some(hwnd) = owner_hwnd(window) {
        OWNER_HWND.store(hwnd, Ordering::SeqCst);
    }
}

/// Returns `true` when the built-in browser is currently active in standalone /
/// agent-controlled mode (so `shell.rs` must not auto-hide it while Projects
/// Browser is closed).
pub fn is_agent_active() -> bool {
    AGENT_ACTIVE.load(Ordering::SeqCst)
}

/// Opens the built-in `Gestu Browser` in a popped-out window (or drives it if
/// already visible) and optionally navigates to `url`. Works from Chat, Harness,
/// Projects, or the debug bridge without self-hiding.
pub fn open_detached(url: Option<&str>) -> bool {
    let normalized = match url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match normalize_address(raw) {
            Some(u) => Some(u),
            None => return false,
        },
        None => None,
    };
    AGENT_ACTIVE.store(true, Ordering::SeqCst);
    SUPPRESSED.store(false, Ordering::SeqCst);
    REPORT_BLOCK_LOGGED.store(false, Ordering::SeqCst);
    if let Some(ref u) = normalized {
        *current_url_slot()
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = u.clone();
    }
    send_host(HostCmd::AgentEnsureOpen {
        url: normalized,
        load_tx: None,
        behind_owner: false,
    });
    true
}
/// Set by [`hide`]: while suppressed, `report` is a no-op and
/// `end_frame` can only flush `None`, so a stale canvas repaint can
/// never resurrect (or keep alive) a hidden pane. Cleared by
/// [`navigate`] (every open path navigates).
static SUPPRESSED: AtomicBool = AtomicBool::new(false);
/// One-shot latch so a suppressed `report()` logs once per open
/// episode instead of every frame (diagnostic for stale-canvas
/// repaints after close).
static REPORT_BLOCK_LOGGED: AtomicBool = AtomicBool::new(false);
/// Bumped by every unblocked `report()`. `end_frame` compares it
/// against the sequence it last flushed: no bump since then means the
/// placeholder canvas did not paint this frame (route switch, review
/// takeover, any unmount) — the pane must collapse THIS frame instead
/// of waiting for a second idle frame that may never come.
static REPORT_SEQ: AtomicU64 = AtomicU64::new(0);
static LAST_FLUSH_SEQ: Mutex<u64> = Mutex::new(0);

fn token() -> &'static str {
    TOKEN.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

fn history() -> Arc<Mutex<History>> {
    HISTORY
        .get_or_init(|| Arc::new(Mutex::new(History::new())))
        .clone()
}

fn current_url_slot() -> Arc<Mutex<String>> {
    CURRENT_URL
        .get_or_init(|| Arc::new(Mutex::new(DEFAULT_START_URL.to_string())))
        .clone()
}

/// The URL the pane is showing (host-side mirror; updates on commit).
pub fn current_url() -> String {
    current_url_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// Host-side mirror of the armed state (the controller's
/// `browser_design_mode` is the UI-facing source of truth).
#[allow(dead_code)]
pub fn design_mode() -> bool {
    DESIGN_MODE.load(Ordering::SeqCst)
}

/// Lets pick/URL notifications reach the UI thread. Called once at startup.
pub fn set_ui_sender(tx: tokio::sync::mpsc::UnboundedSender<UiNotification>) {
    let _ = UI_TX.set(tx);
}

/// Sets the app data dir; the pane keeps its own WebView2 user-data
/// folder under `data_dir/browser-webview2` (never the widgets' dir).
pub fn set_data_dir(dir: std::path::PathBuf) {
    let _ = DATA_DIR.set(dir);
}

fn owner_hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Called from the Browser view's placeholder canvas while the frame is
/// laid out: records where the pane is and how much of it is visible.
/// No-op while [`hide`] has suppressed the pane (see root-cause note
/// on `hide`): a stationary/stale canvas must not resurrect it.
pub fn report(bounds: Bounds<Pixels>, window: &Window) {
    if SUPPRESSED.load(Ordering::SeqCst) {
        if !REPORT_BLOCK_LOGGED.swap(true, Ordering::SeqCst) {
            tracing::info!(
                "browser_pane report() blocked while suppressed (first this episode)"
            );
        }
        return;
    }
    let Some(owner) = owner_hwnd(window) else { return };
    let scale = window.scale_factor();
    let mask = window.content_mask().bounds;
    let px = |v: Pixels| (f32::from(v) * scale).round() as i32;
    let rect = [
        px(bounds.origin.x),
        px(bounds.origin.y),
        px(bounds.size.width),
        px(bounds.size.height),
    ];
    let visible = bounds.intersect(&mask);
    let clip = [
        px(visible.origin.x),
        px(visible.origin.y),
        px(visible.size.width).max(0),
        px(visible.size.height).max(0),
    ];
    if clip[2] <= 0 || clip[3] <= 0 {
        return;
    }
    *lock_recover(&FRAME) = Some(Placement { owner, rect, clip });
    REPORT_SEQ.fetch_add(1, Ordering::SeqCst);
}

/// Explicitly hide the pane NOW (no frame inference). Idempotent and
/// cheap when already hidden; safe to call every frame from the shell
/// render tail while the Browser view is closed.
///
/// ROOT CAUSE of the S4 live-E2E stuck pane (Design Mode pick closes
/// the GPUI view, native WebView2 stayed visible): hiding depended
/// solely on `end_frame` flushing an empty frame. In the closing
/// frame GPUI can still prepaint the just-removed placeholder canvas
/// with its last bounds, so `report` re-populated `FRAME` with the
/// same placement already in `LAST_SENT` — the dedupe in `end_frame`
/// then swallowed the show→hide transition, and with the screen idle
/// no further frame ran to self-heal. The explicit `Hide` command
/// plus report suppression below removes both failure legs: `hide`
/// clears any queued placement, blocks further reports until the
/// next `navigate`, and tells the host directly.
///
/// Second defect found on re-inspection (fixed here): the first
/// `hide()` took `LAST_SENT` *before* attempting the send, so if the
/// send was skipped (`HOST.get()` absent/poisoned at that moment)
/// the dedupe state was already cleared while the host was never
/// told — `end_frame` then saw `None == None` and never flushed the
/// hide either. Now `LAST_SENT` is taken only after a confirmed
/// send; a skipped send leaves dedupe intact so the next
/// `end_frame` still flushes `Frame(None)`.
pub fn hide() {
    let already = SUPPRESSED.swap(true, Ordering::SeqCst);
    *lock_recover(&FRAME) = None;
    let had_placement = lock_recover(&LAST_SENT).is_some();
    // Never spawn the host just to hide: with no host thread there is
    // no window to hide. (The shell render tail calls this every
    // closed frame; the fast path below makes repeats free, and this
    // guard makes the very first pre-browser call free too.)
    let proxy = HOST
        .get()
        .and_then(|slot| slot.lock().ok())
        .and_then(|g| g.clone());
    let host_present = proxy.is_some();
    if already && !had_placement {
        return;
    }
    let sent = proxy
        .as_ref()
        .is_some_and(|p| p.send_event(HostCmd::Hide).is_ok());
    if sent {
        let _ = lock_recover(&LAST_SENT).take();
    }
    tracing::info!(
        already,
        had_placement,
        host_present,
        sent,
        "browser_pane::hide"
    );
}

/// Called once at the end of every frame (alongside the inline-widget
/// flush). `covered` hides the pane (a menu/dialog/modal is over it).
/// Geometry only — visibility off-transitions go through [`hide`].
pub fn end_frame(covered: bool) {
    let mut frame = lock_recover(&FRAME).take();
    let suppressed = SUPPRESSED.load(Ordering::SeqCst);
    // Stale-frame collapse: no `report()` since the last flush means
    // the placeholder did not paint this frame (the Browser view was
    // deselected — route switch or another view took its slot). The
    // queued placement is from a previous frame, so treat this frame
    // as empty and hide NOW: waiting for the next frame to notice can
    // strand the native window forever once GPUI goes idle.
    let seq = REPORT_SEQ.load(Ordering::SeqCst);
    let fresh = {
        let mut seen = lock_recover(&LAST_FLUSH_SEQ);
        let was = *seen;
        *seen = seq;
        seq != was
    };
    if !fresh {
        frame = None;
    }
    if covered || suppressed {
        frame = None;
    }
    let mut last = lock_recover(&LAST_SENT);
    if *last == frame {
        return;
    }
    let transition = match (&*last, &frame) {
        (None, Some(_)) => Some("show"),
        (Some(_), None) => Some("hide"),
        _ => None,
    };
    *last = frame.clone();
    drop(last);
    if let Some(proxy) = host_proxy() {
        let _ = proxy.send_event(HostCmd::Frame(frame));
    }
    if let Some(transition) = transition {
        tracing::info!(
            transition,
            covered,
            suppressed,
            "browser_pane end_frame transition sent"
        );
    }
}

fn send_host(cmd: HostCmd) {
    if let Some(proxy) = host_proxy() {
        let _ = proxy.send_event(cmd);
    }
}

/// Navigate the pane (address-bar text is normalized first). Returns
/// `false` — and touches nothing — for forbidden/empty input.
pub fn navigate(raw: &str) -> bool {
    let Some(url) = normalize_address(raw) else {
        return false;
    };
    // Opening/navigation re-arms reporting (see `hide`).
    SUPPRESSED.store(false, Ordering::SeqCst);
    REPORT_BLOCK_LOGGED.store(false, Ordering::SeqCst);
    tracing::info!(url = %url, "browser_pane navigate");
    *current_url_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = url.clone();
    send_host(HostCmd::Navigate(url));
    true
}

pub fn back() {
    send_host(HostCmd::Back);
}

pub fn forward() {
    send_host(HostCmd::Forward);
}

pub fn reload() {
    send_host(HostCmd::Reload);
}

/// Reserved for back/forward button enablement (v1 buttons always
/// fire; the webview no-ops at the stack ends).
#[allow(dead_code)]
pub fn can_go_back() -> bool {
    history()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .can_go_back()
}

#[allow(dead_code)]
pub fn can_go_forward() -> bool {
    history()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .can_go_forward()
}

/// S4b: pop the pane out into its own decorated window. Sent even
/// before the native pane exists — the host remembers `pending_pop`
/// and applies it right after creating the first window. Does NOT
/// touch SUPPRESSED (pop/dock never re-arm reporting; only
/// [`navigate`] does).
pub fn pop_out() {
    tracing::info!("browser_pane::pop_out requested");
    send_host(HostCmd::PopOut);
}

/// S4b: dock a popped-out pane back into the GPUI placeholder. The
/// next `Frame(Some)` places it (the host clears `applied` on Dock
/// so geometry + region + show state are re-applied). Does NOT touch
/// SUPPRESSED.
pub fn dock() {
    tracing::info!("browser_pane::dock requested");
    send_host(HostCmd::Dock);
}

/// Divider drag in flight: hide/show the native window without the
/// suppression latch (see `HostCmd::DragHide`). Release re-places at
/// the dragged width.
pub fn drag_hide(hidden: bool) {
    send_host(HostCmd::DragHide(hidden));
}

/// Arm/disarm Design Mode in the page (the picker script itself is
/// always installed but inert until armed here).
pub fn set_design_mode(on: bool) {
    DESIGN_MODE.store(on, Ordering::SeqCst);
    send_host(HostCmd::SetDesignMode(on));
}

fn host_proxy() -> Option<tao::event_loop::EventLoopProxy<HostCmd>> {
    let slot = HOST.get_or_init(|| Mutex::new(None));
    let mut guard = lock_recover(&slot);
    if guard.is_none() {
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("gestu-browser-pane".into())
            .spawn(move || run_host(tx));
        if spawned.is_err() {
            return None;
        }
        *guard = rx.recv_timeout(Duration::from_secs(5)).ok();
    }
    guard.clone()
}

// --- Host thread (own tao event loop, singleton Live) ------------------------

type AppliedGeometry = ([i32; 4], [i32; 4], (i32, i32));

struct Live {
    window: tao::window::Window,
    webview: wry::WebView,
    owner: isize,
    rect: [i32; 4],
    clip: [i32; 4],
    applied: Option<AppliedGeometry>,
    visible: bool,
    /// S4b: popped out — the user owns the window geometry; `place()`
    /// must not run (Frame(Some) still refreshes the shadow
    /// rect/clip/owner above so a later Dock lands correctly).
    popped: bool,
    /// Divider drag in flight: shadow rect/clip keep tracking from
    /// Frames, but the native window stays hidden until release.
    drag_hidden: bool,
}

fn owner_visible(owner: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let hwnd = HWND(owner as _);
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

fn client_origin(owner: isize) -> Option<(i32, i32)> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    if !owner_visible(owner) {
        return None;
    }
    let mut p = POINT { x: 0, y: 0 };
    let ok = unsafe { ClientToScreen(HWND(owner as _), &mut p) };
    ok.as_bool().then_some((p.x, p.y))
}

/// Remove any window region (S4b pop-out: the decorated window must
/// paint its full frame, not the docked clip rect).
fn clear_region(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::SetWindowRgn;
    unsafe {
        let _ = SetWindowRgn(HWND(hwnd as _), None, true);
    }
}

fn show_noactivate(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
    unsafe {
        let _ = ShowWindow(HWND(hwnd as _), SW_SHOWNOACTIVATE);
    }
}

/// Dynamically sets or clears the Win32 owner window (`GWLP_HWNDPARENT`) on a
/// top-level (non-`WS_CHILD`) HWND.
///
/// Passing `owner = 0` detaches ownership completely so Windows stops locking
/// `Gestu Browser` above the main Gestu Desktop chat window in Z-order.
/// Passing a valid `owner` re-attaches ownership when docking back inside Projects.
fn set_window_owner(hwnd: isize, owner: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWLP_HWNDPARENT, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SetWindowPos,
    };
    unsafe {
        let wnd = HWND(hwnd as _);
        #[cfg(target_pointer_width = "64")]
        {
            use windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
            let _ = SetWindowLongPtrW(wnd, GWLP_HWNDPARENT, owner);
        }
        #[cfg(target_pointer_width = "32")]
        {
            use windows::Win32::UI::WindowsAndMessaging::SetWindowLongW;
            let _ = SetWindowLongW(wnd, GWLP_HWNDPARENT, owner as i32);
        }
        let _ = SetWindowPos(
            wnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Shows an unowned top-level window without stealing focus AND places it
/// immediately behind `owner` (the chat window) in Z-order — or at the bottom
/// of the Z-order if `owner` is minimized/unavailable — so agent-initiated
/// browsing never pops over top of the user's chat window.
fn show_behind_owner(hwnd: isize, owner: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
    };
    unsafe {
        let wnd = HWND(hwnd as _);
        let insert_after = if owner != 0 && owner_visible(owner) {
            HWND(owner as _)
        } else {
            HWND_BOTTOM
        };
        let _ = SetWindowPos(
            wnd,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// Drops an already-visible unowned window immediately behind `owner` without
/// changing visibility or stealing focus.
fn place_behind_owner(hwnd: isize, owner: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    if owner == 0 || !owner_visible(owner) {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as _),
            Some(HWND(owner as _)),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Raw `SW_HIDE`. This MUST bypass tao's `set_visible`: `place()`
/// shows the window with raw `ShowWindow(SW_SHOWNOACTIVATE)`, so
/// tao's cached visible flag stays false and `set_visible(false)`
/// no-ops — the window stays on screen after `hide()` (live-caught:
/// host logged `after=false` while the HWND remained visible).
fn hide_window(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
    unsafe {
        let _ = ShowWindow(HWND(hwnd as _), SW_HIDE);
    }
}

fn set_region(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
    unsafe {
        let rgn = CreateRectRgn(x, y, x + w, y + h);
        SetWindowRgn(HWND(hwnd as _), Some(rgn), true);
    }
}

impl Live {
    fn set_drag_hidden(&mut self, hidden: bool) {
        use tao::platform::windows::WindowExtWindows;
        self.drag_hidden = hidden;
        if hidden {
            if self.visible {
                hide_window(self.window.hwnd());
                self.visible = false;
                self.applied = None;
            }
        } else if !self.popped {
            self.place();
        }
    }

    fn place(&mut self) {
        if self.drag_hidden {
            return;
        }
        use tao::platform::windows::WindowExtWindows;
        let Some(origin) = client_origin(self.owner) else { return };
        let state = (self.rect, self.clip, origin);
        if self.applied == Some(state) && self.visible {
            return;
        }
        let [x, y, w, h] = self.rect;
        self.window
            .set_outer_position(tao::dpi::PhysicalPosition::new(origin.0 + x, origin.1 + y));
        self.window
            .set_inner_size(tao::dpi::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
        let _ = self.webview.set_bounds(wry::Rect {
            position: tao::dpi::PhysicalPosition::new(0, 0).into(),
            size: tao::dpi::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32).into(),
        });
        let [cx, cy, cw, ch] = self.clip;
        set_region(self.window.hwnd(), cx - x, cy - y, cw, ch);
        if !self.visible {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
            unsafe {
                let _ = ShowWindow(HWND(self.window.hwnd() as _), SW_SHOWNOACTIVATE);
            }
            self.visible = true;
        }
        self.applied = Some(state);
    }

    fn hide(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        self.drag_hidden = false;
        if self.visible {
            // Raw SW_HIDE (see `hide_window`): tao's set_visible would
            // no-op here because place() showed us raw.
            hide_window(self.window.hwnd());
            self.visible = false;
            self.applied = None;
        }
    }

    /// S4b: screen origin of the pane's shadow rect — owner client
    /// origin plus the last reported pane rect. Falls back to the
    /// origin captured by the last `place()` when the owner is
    /// currently not visible (iconic/hidden), then to the raw rect.
    fn screen_pane_origin(&self) -> (i32, i32) {
        let origin = client_origin(self.owner)
            .or_else(|| self.applied.map(|a| a.2))
            .unwrap_or((0, 0));
        (
            origin.0.saturating_add(self.rect[0]),
            origin.1.saturating_add(self.rect[1]),
        )
    }

    /// S4b: undock into an independent, UNOWNED top-level window so the user
    /// can freely bring the Gestu chat window in front of `Gestu Browser` (and
    /// minimize either window independently). When `behind_owner` is `true`
    /// (agent tool calls), the newly shown window is inserted immediately
    /// behind the chat window in Z-order so autonomous browsing never jumps
    /// over top of the conversation.
    fn pop_out(&mut self, behind_owner: bool) -> ((i32, i32), (u32, u32)) {
        use tao::platform::windows::WindowExtWindows;
        let hwnd = self.window.hwnd();
        // Detach Win32 owner BEFORE showing / adding taskbar button so DWM
        // stops forcing this window above the Gestu Desktop chat window.
        set_window_owner(hwnd, 0);
        self.window.set_always_on_top(false);
        self.window.set_decorations(true);
        self.window.set_resizable(true);
        let _ = self.window.set_skip_taskbar(false);
        clear_region(hwnd);
        let (work_w, work_h) = primary_work_area();
        let (pos, size) = pop_geometry_in_work_area(
            self.screen_pane_origin(),
            (self.rect[2], self.rect[3]),
            work_w,
            work_h,
        );
        self.window
            .set_outer_position(tao::dpi::PhysicalPosition::new(pos.0, pos.1));
        self.window
            .set_inner_size(tao::dpi::PhysicalSize::new(size.0, size.1));
        self.window.set_title("Gestu Browser");
        // Inner size after decorations may differ from the request;
        // stretch the webview over whatever the client area is now.
        let inner = self.window.inner_size();
        let _ = self.webview.set_bounds(wry::Rect {
            position: tao::dpi::PhysicalPosition::new(0, 0).into(),
            size: inner.into(),
        });
        self.popped = true;
        self.applied = None;
        if !self.visible {
            if behind_owner {
                show_behind_owner(hwnd, self.owner);
            } else {
                show_noactivate(hwnd);
            }
            self.visible = true;
        } else if behind_owner {
            place_behind_owner(hwnd, self.owner);
        }
        (pos, size)
    }

    /// S4b: re-dock. Re-attaches Win32 ownership to the main Gestu window so
    /// the borderless docked overlay stays above the Projects surface, disables
    /// decorations + resize, removes the taskbar tab, and clears `applied` so
    /// the next `place()` re-applies pane geometry + clip region.
    fn dock(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        let hwnd = self.window.hwnd();
        self.popped = false;
        if self.owner != 0 {
            set_window_owner(hwnd, self.owner);
        }
        self.window.set_decorations(false);
        self.window.set_resizable(false);
        let _ = self.window.set_skip_taskbar(true);
        self.applied = None;
    }

    fn set_pick_mode(&self, on: bool) {
        let _ = self.webview.evaluate_script(&format!(
            "window.__gestuSetPickMode&&window.__gestuSetPickMode({})",
            on
        ));
    }
}

fn run_host(ready: std::sync::mpsc::Sender<tao::event_loop::EventLoopProxy<HostCmd>>) {
    use tao::event::{Event, StartCause};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::run_return::EventLoopExtRunReturn;
    use tao::platform::windows::EventLoopBuilderExtWindows;

    let mut event_loop = EventLoopBuilder::<HostCmd>::with_user_event()
        .with_any_thread(true)
        .build();
    let proxy = event_loop.create_proxy();
    let _ = ready.send(proxy.clone());

    let mut web_ctx = DATA_DIR.get().map(|dir| {
        let wv_dir = dir.join("browser-webview2");
        if let Err(err) = std::fs::create_dir_all(&wv_dir) {
            tracing::warn!(
                error = %err,
                dir = %wv_dir.display(),
                "failed to create browser webview2 data directory"
            );
        }
        wry::WebContext::new(Some(wv_dir))
    });
    let mut live: Option<Live> = None;
    let mut desired_url = current_url();
    let mut pick_armed = false;
    // S4b: PopOut arrived before the first window existed; applied
    // immediately after creation (geometry from that placement).
    let mut pending_pop = false;
    let mut pending_loads: Vec<oneshot::Sender<String>> = Vec::new();
    let hist = history();
    let cur = current_url_slot();

    event_loop.run_return(move |event, target, control_flow| {
        // Only run the 33ms owner-follow tick while docked and visible; popped
        // windows are independent unowned top-level windows.
        let follow = live
            .as_ref()
            .is_some_and(|l| should_poll_owner(l.visible, l.popped));
        *control_flow = if follow {
            ControlFlow::WaitUntil(Instant::now() + FOLLOW_INTERVAL)
        } else {
            ControlFlow::Wait
        };
        match event {
            Event::UserEvent(cmd) => match cmd {
                HostCmd::Frame(Some(p)) => {
                    let was_visible = live.as_ref().map(|l| l.visible);
                    if was_visible != Some(true) {
                        tracing::info!(
                            was_visible,
                            live_present = was_visible.is_some(),
                            rect = ?p.rect,
                            "browser_pane host Frame(Some) while hidden/none — (re)showing"
                        );
                    }
                    if live.is_none()
                        && let Some(l) = create_pane(
                            web_ctx.as_mut(),
                            target,
                            &proxy,
                            &p,
                            &desired_url,
                            should_attach_owner(pending_pop),
                        )
                    {
                        live = Some(l);
                        if pick_armed
                            && let Some(l) = live.as_ref()
                        {
                            l.set_pick_mode(true);
                        }
                        if pending_pop {
                            pending_pop = false;
                            if let Some(l) = live.as_mut() {
                                let (pos, size) = l.pop_out(false);
                                tracing::info!(
                                    pos = ?pos,
                                    size = ?size,
                                    "browser popped out (pending, applied at creation)"
                                );
                            }
                        }
                    }
                    if let Some(l) = live.as_mut() {
                        l.owner = p.owner;
                        l.rect = p.rect;
                        l.clip = p.clip;
                        // S4b: while popped the user owns the geometry —
                        // shadow rect/clip/owner above still refresh (so
                        // Dock lands right) but place()/region never run.
                        if !l.popped {
                            l.place();
                        }
                    }
                }
                HostCmd::Frame(None) => {
                    let before = live.as_ref().map(|l| l.visible);
                    // S4b: an empty frame (covered transient, route
                    // switch without a report) must not hide a popped
                    // window — visibility there is owner/OS-managed.
                    // Closing the Browser view sends Dock + explicit
                    // Hide, which always land (see below).
                    let popped = live.as_ref().is_some_and(|l| l.popped);
                    if popped {
                        tracing::info!("browser_pane host Frame(None) ignored while popped");
                    } else if let Some(l) = live.as_mut() {
                        l.hide();
                    }
                    let after = live.as_ref().map(|l| l.visible);
                    tracing::info!(
                        before,
                        after,
                        live_present = before.is_some(),
                        "browser_pane host Frame(None) received"
                    );
                }
                HostCmd::Hide => {
                    let before = live.as_ref().map(|l| l.visible);
                    pending_pop = false;
                    AGENT_ACTIVE.store(false, Ordering::SeqCst);
                    if let Some(l) = live.as_mut() {
                        // S4b belt-and-suspenders: an explicit Hide
                        // always lands docked + hidden, even if a
                        // close path forgot the Dock first.
                        if l.popped {
                            l.dock();
                        }
                        l.hide();
                    }
                    let after = live.as_ref().map(|l| l.visible);
                    tracing::info!(
                        before,
                        after,
                        live_present = before.is_some(),
                        "browser_pane host Hide received"
                    );
                }
                HostCmd::Navigate(url) => {
                    desired_url = url.clone();
                    hist.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .commit(&url);
                    if let Some(l) = live.as_ref() {
                        let _ = l.webview.load_url(&url);
                    }
                }
                HostCmd::Back => {
                    hist.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .apply_back();
                    if let Some(l) = live.as_ref() {
                        let _ = l.webview.go_back();
                    }
                }
                HostCmd::Forward => {
                    hist.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .apply_forward();
                    if let Some(l) = live.as_ref() {
                        let _ = l.webview.go_forward();
                    }
                }
                HostCmd::Reload => {
                    if let Some(l) = live.as_ref() {
                        let _ = l.webview.reload();
                    }
                }
                HostCmd::SetDesignMode(on) => {
                    pick_armed = on;
                    if let Some(l) = live.as_ref() {
                        l.set_pick_mode(on);
                    }
                }
                HostCmd::FocusParent => {
                    if let Some(l) = live.as_ref() {
                        let _ = l.webview.focus_parent();
                    }
                }
                HostCmd::PageLoaded(url) => {
                    if is_allowed_navigation(&url) {
                        hist.lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .commit(&url);
                    }
                    *cur.lock().unwrap_or_else(|p| p.into_inner()) = url.clone();
                    // A fresh page reinstalled the inert picker; re-arm.
                    if pick_armed
                        && let Some(l) = live.as_ref()
                    {
                        l.set_pick_mode(true);
                    }
                    if let Some(tx) = UI_TX.get() {
                        let _ = tx.send(UiNotification::BrowserUrlChanged(url.clone()));
                    }
                    for waiter in pending_loads.drain(..) {
                        let _ = waiter.send(url.clone());
                    }
                }
                HostCmd::PopOut => match live.as_mut() {
                    Some(l) => {
                        if next_popped(l.popped, PopCmd::PopOut) == l.popped {
                            tracing::info!("browser pop-out ignored: already popped");
                        } else {
                            let (pos, size) = l.pop_out(false);
                            tracing::info!(pos = ?pos, size = ?size, "browser popped out");
                        }
                    }
                    None => {
                        pending_pop = true;
                        tracing::info!("browser pop-out pending (no live pane yet)");
                    }
                },
                HostCmd::DragHide(hidden) => {
                    if let Some(l) = live.as_mut() {
                        l.set_drag_hidden(hidden);
                    }
                }
                HostCmd::Dock => {
                    pending_pop = false;
                    AGENT_ACTIVE.store(false, Ordering::SeqCst);
                    match live.as_mut() {
                        Some(l) => {
                            if next_popped(l.popped, PopCmd::Dock) == l.popped {
                                tracing::info!("browser dock ignored: already docked");
                            } else {
                                l.dock();
                                tracing::info!("browser docked");
                            }
                        }
                        None => {
                            tracing::info!("browser dock ignored: no live pane");
                        }
                    }
                }
                HostCmd::AgentEnsureOpen {
                    url,
                    load_tx,
                    behind_owner,
                } => {
                    if let Some(u) = url.as_ref() {
                        desired_url = u.clone();
                        hist.lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .commit(u);
                    }
                    if let Some(tx) = load_tx {
                        pending_loads.push(tx);
                    }
                    if live.is_none() {
                        let (work_w, work_h) = primary_work_area();
                        let w = (work_w - 160).clamp(900, 1200);
                        let h = (work_h - 140).clamp(620, 820);
                        let x = (work_w - w - 48).max(24);
                        let y = ((work_h - h) / 2).max(24);
                        let p = Placement {
                            owner: OWNER_HWND.load(Ordering::SeqCst),
                            rect: [x, y, w, h],
                            clip: [x, y, w, h],
                        };
                        if let Some(mut l) = create_pane(
                            web_ctx.as_mut(),
                            target,
                            &proxy,
                            &p,
                            &desired_url,
                            should_attach_owner(true),
                        ) {
                            let _ = l.pop_out(behind_owner);
                            live = Some(l);
                        } else {
                            for waiter in pending_loads.drain(..) {
                                let _ = waiter.send(desired_url.clone());
                            }
                        }
                    } else if let Some(l) = live.as_mut() {
                        if !l.visible {
                            if !l.popped {
                                let _ = l.pop_out(behind_owner);
                            } else {
                                use tao::platform::windows::WindowExtWindows;
                                if behind_owner {
                                    show_behind_owner(l.window.hwnd(), l.owner);
                                } else {
                                    show_noactivate(l.window.hwnd());
                                }
                                l.visible = true;
                            }
                        }
                        if let Some(u) = url.as_ref() {
                            let cur_now = cur.lock().unwrap_or_else(|p| p.into_inner()).clone();
                            let cur_base = cur_now.split('#').next().unwrap_or(&cur_now);
                            let target_base = u.split('#').next().unwrap_or(u);
                            if cur_now == *u && !u.contains('#') {
                                let _ = l.webview.reload();
                            } else if u.contains('#') && cur_base == target_base {
                                let _ = l.webview.load_url(u);
                                if let Some(tx) = pending_loads.pop() {
                                    let _ = tx.send(u.clone());
                                }
                            } else {
                                let _ = l.webview.load_url(u);
                            }
                        } else if let Some(tx) = pending_loads.pop() {
                            let _ = tx.send(current_url());
                        }
                    }
                }
                HostCmd::AgentHistory { action, load_tx } => {
                    if let Some(l) = live.as_ref() {
                        pending_loads.push(load_tx);
                        match action.as_str() {
                            "back" => {
                                hist.lock().unwrap_or_else(|p| p.into_inner()).apply_back();
                                let _ = l.webview.go_back();
                            }
                            "forward" => {
                                hist.lock().unwrap_or_else(|p| p.into_inner()).apply_forward();
                                let _ = l.webview.go_forward();
                            }
                            _ => {
                                let _ = l.webview.reload();
                            }
                        }
                    } else {
                        let _ = load_tx.send(current_url());
                    }
                }
                HostCmd::RegisterLoadWaiter(tx) => {
                    pending_loads.push(tx);
                }
                HostCmd::EvalRpc { req_id, script } => {
                    if live.is_none() {
                        let (work_w, work_h) = primary_work_area();
                        let w = (work_w - 160).clamp(900, 1200);
                        let h = (work_h - 140).clamp(620, 820);
                        let x = (work_w - w - 48).max(24);
                        let y = ((work_h - h) / 2).max(24);
                        let p = Placement {
                            owner: OWNER_HWND.load(Ordering::SeqCst),
                            rect: [x, y, w, h],
                            clip: [x, y, w, h],
                        };
                        if let Some(mut l) = create_pane(
                            web_ctx.as_mut(),
                            target,
                            &proxy,
                            &p,
                            &desired_url,
                            should_attach_owner(true),
                        ) {
                            let _ = l.pop_out(true);
                            live = Some(l);
                        }
                    }
                    if let Some(l) = live.as_ref() {
                        let tok = token();
                        let wrapped = format!(
                            "(async function(){{\
                             var __t={tok:?},__id={req_id:?};\
                             function __send(ok,v){{try{{window.ipc.postMessage(__t+'\\n'+JSON.stringify({{t:'rpc',id:__id,ok:ok,v:v}}));}}catch(e){{}}}}\
                             try{{\
                               var __r = await (async function(){{\n{script}\n}})();\
                               __send(true, __r === undefined ? null : __r);\
                             }}catch(__err){{\
                               __send(false, String(__err && __err.stack ? __err.stack : __err));\
                             }}\
                            }})();"
                        );
                        if let Err(err) = l.webview.evaluate_script(&wrapped)
                            && let Some(tx) = lock_recover(pending_rpc()).remove(&req_id)
                        {
                            let _ = tx.send(Err(format!("WebView2 evaluate_script failed: {err}")));
                        }
                    } else if let Some(tx) = lock_recover(pending_rpc()).remove(&req_id) {
                        let _ = tx.send(Err("Built-in WebView2 browser could not be created.".into()));
                    }
                }
                HostCmd::CaptureScreenshot { out_dir, reply_tx } => {
                    if let Some(l) = live.as_ref() {
                        use tao::platform::windows::WindowExtWindows;
                        let hwnd = l.window.hwnd();
                        let url = current_url();
                        let res = capture_hwnd_jpeg(hwnd, &out_dir).map(|(path, w, h)| {
                            serde_json::json!({
                                "success": true,
                                "path": path.display().to_string(),
                                "_inline_image_path": path.display().to_string(),
                                "width": w,
                                "height": h,
                                "url": url,
                            })
                        });
                        let _ = reply_tx.send(res);
                    } else {
                        let _ = reply_tx.send(Err("Built-in browser is not open yet; call browser_navigate first.".into()));
                    }
                }
                HostCmd::CdpCall {
                    method,
                    params_json,
                    reply_tx,
                } => {
                    if let Some(l) = live.as_ref() {
                        use wry::WebViewExtWindows as _;
                        let reply_slot = Arc::new(Mutex::new(Some(reply_tx)));
                        let ctrl = l.webview.controller();
                        match unsafe { ctrl.CoreWebView2() } {
                            Ok(core) => {
                                let m_h = windows::core::HSTRING::from(method.as_str());
                                let p_h = windows::core::HSTRING::from(params_json.as_str());
                                let method_cb = method.clone();
                                let slot_cb = Arc::clone(&reply_slot);
                                let handler =
                                    webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(
                                        Box::new(move |error, res| {
                                            let out = match error {
                                                Ok(()) => Ok(res),
                                                Err(e) => Err(format!(
                                                    "WebView2 CDP {method_cb} error: {e}"
                                                )),
                                            };
                                            if let Some(tx) = lock_recover(&slot_cb).take() {
                                                let _ = tx.send(out);
                                            }
                                            Ok(())
                                        }),
                                    );
                                if let Err(e) =
                                    unsafe { core.CallDevToolsProtocolMethod(&m_h, &p_h, &handler) }
                                    && let Some(tx) = lock_recover(&reply_slot).take()
                                {
                                    let _ = tx.send(Err(format!(
                                        "WebView2 CDP {method} call failed: {e}"
                                    )));
                                }
                            }
                            Err(e) => {
                                if let Some(tx) = lock_recover(&reply_slot).take() {
                                    let _ = tx.send(Err(format!(
                                        "WebView2 CoreWebView2 unavailable: {e}"
                                    )));
                                }
                            }
                        }
                    } else {
                        let _ = reply_tx.send(Err(
                            "Built-in browser is not open yet; call browser_navigate first.".into(),
                        ));
                    }
                }
            },
            Event::WindowEvent {
                event: tao::event::WindowEvent::CloseRequested,
                window_id,
                ..
            } => {
                if let Some(l) = live.as_mut().filter(|l| l.window.id() == window_id) {
                    use tao::platform::windows::WindowExtWindows;
                    AGENT_ACTIVE.store(false, Ordering::SeqCst);
                    hide_window(l.window.hwnd());
                    l.visible = false;
                    // Reset decorations/ownership back to docked state while hidden so a
                    // later docked Projects open lands cleanly without frame artifacts.
                    l.dock();
                    if let Some(tx) = UI_TX.get() {
                        let _ = tx.send(UiNotification::BrowserClosed);
                    }
                    tracing::info!("browser popped window CloseRequested -> hidden cleanly");
                }
            }
            // S4b: user resized the popped window — stretch the
            // webview over the new client area (docked windows are
            // non-resizable, so this only fires while popped).
            Event::WindowEvent {
                event: tao::event::WindowEvent::Resized(size),
                window_id,
                ..
            } => {
                if let Some(l) = live
                    .as_mut()
                    .filter(|l| l.popped && l.window.id() == window_id)
                {
                    let _ = l.webview.set_bounds(wry::Rect {
                        position: tao::dpi::PhysicalPosition::new(0, 0).into(),
                        size: size.into(),
                    });
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                if let Some(l) = live.as_mut()
                    && !l.popped
                    && l.visible
                {
                    l.place();
                }
            }
            _ => {}
        }
    });
}

fn create_pane(
    web_ctx: Option<&mut wry::WebContext>,
    target: &tao::event_loop::EventLoopWindowTarget<HostCmd>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    p: &Placement,
    start_url: &str,
    attach_owner: bool,
) -> Option<Live> {
    use tao::platform::windows::WindowBuilderExtWindows;
    let mut win_builder = tao::window::WindowBuilder::new()
        .with_title("Gestu Browser")
        .with_decorations(!attach_owner)
        .with_visible(false)
        .with_focused(false)
        .with_resizable(!attach_owner)
        .with_skip_taskbar(attach_owner)
        .with_undecorated_shadow(false)
        .with_inner_size(tao::dpi::PhysicalSize::new(
            p.rect[2].max(1) as u32,
            p.rect[3].max(1) as u32,
        ));
    if attach_owner && p.owner != 0 {
        win_builder = win_builder.with_owner_window(p.owner);
    }
    let window = match win_builder.build(target) {
        Ok(w) => w,
        Err(err) => {
            tracing::warn!(error = %err, "failed to create browser host window");
            return None;
        }
    };

    let tok = token().to_string();
    let new_win_proxy = proxy.clone();
    let load_proxy = proxy.clone();
    let ipc_proxy = proxy.clone();
    let init = init_script().replace("__GESTU_TOKEN__", &tok);
    let builder = match web_ctx {
        Some(ctx) => wry::WebViewBuilder::new_with_web_context(ctx),
        None => wry::WebViewBuilder::new(),
    };
    // Initial URL must pass the same allowlist as any navigation.
    let start = if is_allowed_navigation(start_url) {
        start_url.to_string()
    } else {
        DEFAULT_START_URL.to_string()
    };
    let webview = match builder
        .with_url(start)
        .with_initialization_script(init)
        .with_devtools(true)
        .with_focused(false)
        .with_navigation_handler(|url| {
            if !is_allowed_navigation(&url) {
                return false;
            }
            if is_blocked_ad_or_popup_url(&url) {
                BLOCKED_POPUPS.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(url = %url, "browser_pane blocked ad/popup navigation");
                return false;
            }
            true
        })
        .with_new_window_req_handler(move |url, features| {
            let is_popup_window = features.size.is_some() || features.position.is_some();
            if !is_allowed_navigation(&url)
                || is_blocked_ad_or_popup_url(&url)
                || is_popup_window
            {
                BLOCKED_POPUPS.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    url = %url,
                    is_popup_window,
                    "browser_pane blocked popup/ad new-window request"
                );
                return wry::NewWindowResponse::Deny;
            }
            let _ = new_win_proxy.send_event(HostCmd::Navigate(url));
            wry::NewWindowResponse::Deny
        })
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, wry::PageLoadEvent::Finished) {
                let _ = load_proxy.send_event(HostCmd::PageLoaded(url));
            }
        })
        // v1: no downloads from the mini browser (follow-up: save dialog).
        .with_download_started_handler(|_, _| false)
        .with_ipc_handler(move |req| handle_ipc(&ipc_proxy, req.body()))
        .build(&window)
    {
        Ok(wv) => wv,
        Err(err) => {
            tracing::warn!(error = %err, "failed to create browser WebView2");
            return None;
        }
    };
    Some(Live {
        window,
        webview,
        owner: p.owner,
        rect: p.rect,
        clip: p.clip,
        applied: None,
        visible: false,
        popped: false,
        drag_hidden: false,
    })
}

fn handle_ipc(proxy: &tao::event_loop::EventLoopProxy<HostCmd>, body: &str) {
    let Some((tok, json)) = body.split_once('\n') else { return };
    if tok != token() {
        return;
    }
    let Ok(msg) = serde_json::from_str::<serde_json::Value>(json) else { return };
    match msg.get("t").and_then(|t| t.as_str()) {
        Some("esc") => {
            let _ = proxy.send_event(HostCmd::FocusParent);
        }
        Some("pick") => {
            let payload = msg
                .get("v")
                .map(serde_json::Value::to_string)
                .unwrap_or_default();
            // The page disarmed itself on click; mirror that host-side so
            // the toggle reads correctly even before the UI syncs.
            DESIGN_MODE.store(false, Ordering::SeqCst);
            let _ = proxy.send_event(HostCmd::SetDesignMode(false));
            if parse_pick(&payload).is_some()
                && let Some(tx) = UI_TX.get()
            {
                let _ = tx.send(UiNotification::BrowserPick(payload));
            }
        }
        Some("rpc") => {
            if let Some(id) = msg.get("id").and_then(|v| v.as_str())
                && let Some(tx) = lock_recover(pending_rpc()).remove(id)
            {
                let ok = msg.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                let val = msg.get("v").cloned().unwrap_or(serde_json::Value::Null);
                if ok {
                    let _ = tx.send(Ok(val));
                } else {
                    let err_msg = val
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| val.to_string());
                    let _ = tx.send(Err(err_msg));
                }
            }
        }
        _ => {}
    }
}

/// Always installed by the webview builder, inert until the host arms
/// it via `window.__gestuSetPickMode(true)`. Esc/Ctrl+K in the page
/// post `esc` so the host can hand keyboard focus back to GPUI
/// (`webview.focus_parent()`), since GPUI shortcuts die while
/// WebView2 owns the keyboard.
fn init_script() -> String {
    r#"(function(){
if(window.__gestuBrowserInstalled)return;window.__gestuBrowserInstalled=true;
var TOKEN='__GESTU_TOKEN__';
window.__gestuConsoleErrors=window.__gestuConsoleErrors||[];
function __pushErr(level,parts){
  try{
    var s=Array.prototype.map.call(parts,function(x){
      if(typeof x==='string')return x;
      try{return JSON.stringify(x);}catch(_){return String(x);}
    }).join(' ').slice(0,400);
    window.__gestuConsoleErrors.push({level:level,text:s,ts:Date.now()});
    if(window.__gestuConsoleErrors.length>50)window.__gestuConsoleErrors.shift();
  }catch(_){}
}
['error'].forEach(function(lvl){
  var orig=console[lvl];
  if(typeof orig==='function'){
    console[lvl]=function(){__pushErr(lvl,arguments);return orig.apply(console,arguments);};
  }
});
window.addEventListener('error',function(e){__pushErr('exception',[e.message||String(e),e.filename?e.filename+':'+e.lineno:'']);});
window.addEventListener('unhandledrejection',function(e){__pushErr('rejection',[e.reason&&e.reason.message?e.reason.message:String(e.reason)]);});
window.__gestuBlocked={popups:0,overlays:0,dialogs:0,adNodes:0};
window.__gestuBlockedDialogs=[];
try{
  var __origOpen=window.open;
  window.open=function(u){
    window.__gestuBlocked.popups++;
    return null;
  };
  window.alert=function(m){window.__gestuBlocked.dialogs++;window.__gestuBlockedDialogs.push('alert:'+String(m||'').slice(0,120));};
  window.confirm=function(m){window.__gestuBlocked.dialogs++;window.__gestuBlockedDialogs.push('confirm:'+String(m||'').slice(0,120));return false;};
  window.prompt=function(m){window.__gestuBlocked.dialogs++;window.__gestuBlockedDialogs.push('prompt:'+String(m||'').slice(0,120));return null;};
}catch(_){}
var __AD_SRC_RE=/(?:doubleclick\.net|googlesyndication\.com|googleadservices\.com|adservice\.google|googletagservices\.com|2mdn\.net|popads\.net|popcash\.net|propellerads\.com|adsterra\.com|exoclick\.com|juicyads\.com|clickadu\.com|taboola\.com|outbrain\.com|criteo\.|adnxs\.com|amazon-adsystem\.com|rubiconproject\.com|pubmatic\.com|openx\.net|revcontent\.com|mgid\.com|moatads\.com|adsrvr\.org)/i;
var __SAFE_MODAL_RE=/\b(sign[\s-]?in|log[\s-]?in|password|two[\s-]?factor|2fa|passkey|verify|captcha|checkout|payment|cart|billing|mfa|authenticate)\b/i;
var __NAG_MODAL_RE=/\b(cookie|cookies|consent|privacy preferences|we value your privacy|your privacy choices|manage preferences|accept all|newsletter|subscribe|get our app|download the app|enable notifications|turn off adblock|ad\s?blocker|limited time offer|spin to win)\b/i;
function __injectBlockerCss(){
  try{
    if(document.getElementById('__gestu-popup-blocker-css'))return;
    var root=document.head||document.documentElement;
    if(!root)return;
    var st=document.createElement('style');
    st.id='__gestu-popup-blocker-css';
    st.textContent='ins.adsbygoogle,[id^="google_ads_iframe"],[class*="adsbygoogle"],[data-ad-slot],[data-google-query-id],#onetrust-banner-sdk,#onetrust-consent-sdk,#CybotCookiebotDialog,#CybotCookiebotDialogBodyUnderlay,[id^="sp_message_container"],.fc-consent-root,.qc-cmp2-container,.didomi-popup-container,.osano-cm-window,.truste_overlay,.truste_box_overlay,[class*="newsletter-modal" i],[class*="subscribe-popup" i],[class*="exit-intent" i],[id*="ad-overlay" i]{display:none!important;visibility:hidden!important;pointer-events:none!important;}';
    root.appendChild(st);
  }catch(_){}
}
function __sweepNode(n){
  if(!n||n.nodeType!==1)return;
  try{
    var tag=n.tagName;
    if(tag==='IFRAME'||tag==='SCRIPT'){
      var src=n.getAttribute('src')||'';
      if(src&&__AD_SRC_RE.test(src)){
        n.remove();
        window.__gestuBlocked.adNodes++;
        return;
      }
    }
    var st=window.getComputedStyle(n);
    if(!st)return;
    if(st.position==='fixed'||st.position==='sticky'){
      var zi=parseInt(st.zIndex,10)||0;
      if(zi>=50){
        if(n.querySelector&&n.querySelector('input[type="password"],iframe[src*="captcha" i],iframe[src*="turnstile" i],iframe[src*="recaptcha" i],iframe[src*="hcaptcha" i]'))return;
        var sig=((n.id||'')+' '+(typeof n.className==='string'?n.className:'')+' '+(n.innerText||'').slice(0,400));
        if(__NAG_MODAL_RE.test(sig)&&!__SAFE_MODAL_RE.test(sig)){
          n.style.setProperty('display','none','important');
          n.setAttribute('data-gestu-blocked-overlay','1');
          window.__gestuBlocked.overlays++;
          if(document.documentElement&&window.getComputedStyle(document.documentElement).overflow==='hidden'){
            document.documentElement.style.setProperty('overflow','auto','important');
          }
          if(document.body&&window.getComputedStyle(document.body).overflow==='hidden'){
            document.body.style.setProperty('overflow','auto','important');
          }
        }
      }
    }
  }catch(_){}
}
function __sweepPage(){
  __injectBlockerCss();
  try{
    var frames=document.querySelectorAll('iframe[src],script[src]');
    for(var i=0;i<frames.length;i++)__sweepNode(frames[i]);
    var modals=document.querySelectorAll('[role="dialog"],[aria-modal="true"],[class*="modal" i],[class*="popup" i],[class*="overlay" i],[class*="banner" i],[class*="consent" i],[id*="cookie" i],[id*="consent" i]');
    for(var j=0;j<modals.length;j++)__sweepNode(modals[j]);
  }catch(_){}
}
__injectBlockerCss();
if(document.readyState==='loading'){
  document.addEventListener('DOMContentLoaded',__sweepPage,{once:true});
}else{
  __sweepPage();
}
try{
  var __obsTimer=null;
  var __pending=[];
  var __obs=new MutationObserver(function(muts){
    for(var i=0;i<muts.length;i++){
      var added=muts[i].addedNodes;
      for(var j=0;j<added.length;j++){
        if(added[j]&&added[j].nodeType===1)__pending.push(added[j]);
      }
    }
    if(!__obsTimer&&__pending.length){
      __obsTimer=setTimeout(function(){
        __obsTimer=null;
        var batch=__pending.splice(0,80);
        __pending.length=0;
        for(var k=0;k<batch.length;k++)__sweepNode(batch[k]);
      },120);
    }
  });
  __obs.observe(document.documentElement,{childList:true,subtree:true});
}catch(_){}
function post(m){try{window.ipc.postMessage(TOKEN+'\n'+JSON.stringify(m));}catch(e){}}
window.__gestuHost={post:function(t,j){try{window.ipc.postMessage(TOKEN+'\n'+String(t)+'\n'+String(j));}catch(e){}}};
document.addEventListener('keydown',function(e){
if(e.key==='Escape'||((e.ctrlKey||e.metaKey)&&(e.key==='k'||e.key==='K'))){post({t:'esc'});}
},true);
var armed=false,hl=null,hlPrev='';
function clearHl(){if(hl){try{hl.style.outline=hlPrev;}catch(e){}hl=null;}}
function selectorFor(el){
var parts=[],node=el;
while(node&&node.nodeType===1&&node.tagName!=='BODY'&&parts.length<6){
var part=node.tagName.toLowerCase();
if(node.id){part+='#'+node.id;}
else{
var cls=[];try{cls=Array.prototype.slice.call(node.classList||[]).filter(Boolean).slice(0,3);}catch(e){}
if(cls.length)part+='.'+cls.join('.');
var parent=node.parentElement;
if(parent){var sibs=Array.prototype.filter.call(parent.children,function(c){return c.tagName===node.tagName;});if(sibs.length>1){part+=':nth-of-type('+(sibs.indexOf(node)+1)+')';}}
}
parts.unshift(part);node=node.parentElement;
}
return parts.join(' > ').slice(0,300);
}
window.__gestuSetPickMode=function(on){armed=!!on;if(!armed)clearHl();};
document.addEventListener('pointermove',function(e){
if(!armed)return;
var t=e.target;if(!t||t===hl)return;
clearHl();
if(t&&t.style){hl=t;hlPrev=t.style.outline||'';try{t.style.outline='2px solid #4f8ff7';}catch(err){}}
},true);
document.addEventListener('click',function(e){
if(!armed)return;
e.preventDefault();e.stopPropagation();
var el=e.target;if(!el)return;
var r=null;try{var b=el.getBoundingClientRect();r={x:Math.round(b.x),y:Math.round(b.y),width:Math.round(b.width),height:Math.round(b.height)};}catch(err){}
var html='';try{html=(el.outerHTML||'').slice(0,500);}catch(err){}
var txt='';try{txt=(el.innerText||el.textContent||'').trim().slice(0,200);}catch(err){}
window.__gestuSetPickMode(false);
post({t:'pick',v:{selector:selectorFor(el),outerHTML:html,text:txt,rect:r}});
},true);
})();"#
    .to_string()
}

// --- Native Browser Automation Bridge (`gestu_tools::browser::BrowserDriver`) ---

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CaptureMetrics {
    pub(crate) image_w: f64,
    pub(crate) image_h: f64,
    pub(crate) viewport_w: f64,
    pub(crate) viewport_h: f64,
}

static LAST_CAPTURE_METRICS: Mutex<Option<CaptureMetrics>> = Mutex::new(None);

pub(crate) fn resolve_browser_css_coords(
    x: f64,
    y: f64,
    coord_space: &str,
    metrics: Option<CaptureMetrics>,
) -> (f64, f64) {
    if coord_space.eq_ignore_ascii_case("screenshot")
        && let Some(m) = metrics
        && m.image_w > 0.0
        && m.image_h > 0.0
        && m.viewport_w > 0.0
        && m.viewport_h > 0.0
    {
        let vx = (x * (m.viewport_w / m.image_w)).clamp(0.0, (m.viewport_w - 1.0).max(0.0));
        let vy = (y * (m.viewport_h / m.image_h)).clamp(0.0, (m.viewport_h - 1.0).max(0.0));
        return ((vx * 10.0).round() / 10.0, (vy * 10.0).round() / 10.0);
    }
    if let Some(m) = metrics
        && m.viewport_w > 0.0
        && m.viewport_h > 0.0
    {
        return (
            x.clamp(0.0, (m.viewport_w - 1.0).max(0.0)),
            y.clamp(0.0, (m.viewport_h - 1.0).max(0.0)),
        );
    }
    (x.max(0.0), y.max(0.0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CdpKeySpec {
    pub(crate) key: String,
    pub(crate) code: String,
    pub(crate) windows_vk: i32,
    pub(crate) modifiers: i32,
    pub(crate) text: Option<String>,
}

/// Parses a human key or shortcut string (e.g. `"Enter"`, `"Space"`, `"ArrowRight"`, `"Ctrl+A"`,
/// `"Shift+Tab"`, or `"h"`) into Chromium DevTools Protocol `Input.dispatchKeyEvent` fields.
pub(crate) fn parse_cdp_key_spec(raw: &str) -> Option<CdpKeySpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut modifiers = 0i32;
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    for &m in &parts[..parts.len().saturating_sub(1)] {
        match m.to_ascii_lowercase().as_str() {
            "alt" | "option" => modifiers |= 1,
            "ctrl" | "control" => modifiers |= 2,
            "meta" | "cmd" | "command" | "win" | "super" => modifiers |= 4,
            "shift" => modifiers |= 8,
            _ => {}
        }
    }
    let main = *parts.last()?;
    let lower = main.to_ascii_lowercase();
    let (key, code, vk, text) = match lower.as_str() {
        "enter" | "return" => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
        "escape" | "esc" => ("Escape".into(), "Escape".into(), 27, None),
        "tab" => ("Tab".into(), "Tab".into(), 9, None),
        "space" | "spacebar" | " " => (" ".into(), "Space".into(), 32, Some(" ".into())),
        "backspace" => ("Backspace".into(), "Backspace".into(), 8, None),
        "delete" | "del" => ("Delete".into(), "Delete".into(), 46, None),
        "arrowup" | "up" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
        "arrowdown" | "down" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
        "arrowleft" | "left" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
        "arrowright" | "right" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
        "home" => ("Home".into(), "Home".into(), 36, None),
        "end" => ("End".into(), "End".into(), 35, None),
        "pageup" | "pgup" => ("PageUp".into(), "PageUp".into(), 33, None),
        "pagedown" | "pgdn" => ("PageDown".into(), "PageDown".into(), 34, None),
        _ => {
            let mut chars = main.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                // Unknown named key (e.g. F5, Insert): pass through cleanly.
                (main.to_string(), main.to_string(), 0, None)
            } else {
                let upper = ch.to_ascii_uppercase();
                let (code, vk) = if upper.is_ascii_alphabetic() {
                    (format!("Key{upper}"), upper as i32)
                } else if ch.is_ascii_digit() {
                    (format!("Digit{ch}"), ch as i32)
                } else {
                    (String::new(), ch as i32)
                };
                let key_str = if (modifiers & 2) != 0 || (modifiers & 1) != 0 || (modifiers & 4) != 0 {
                    ch.to_ascii_lowercase().to_string()
                } else {
                    ch.to_string()
                };
                let text = if modifiers == 0 || modifiers == 8 {
                    Some(ch.to_string())
                } else {
                    None
                };
                (key_str, code, vk, text)
            }
        }
    };
    Some(CdpKeySpec {
        key,
        code,
        windows_vk: vk,
        modifiers,
        text,
    })
}

async fn cdp_call_async(
    method: &str,
    params: serde_json::Value,
    timeout_secs: u64,
) -> Result<serde_json::Value, String> {
    let (tx, rx) = oneshot::channel();
    let Some(proxy) = host_proxy() else {
        return Err("Built-in browser host thread is unavailable.".into());
    };
    let params_json = params.to_string();
    if proxy
        .send_event(HostCmd::CdpCall {
            method: method.to_string(),
            params_json,
            reply_tx: tx,
        })
        .is_err()
    {
        return Err(format!("Failed to dispatch CDP {method} to built-in browser."));
    }
    let raw = match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(res)) => res?,
        Ok(Err(_)) => return Err(format!("Browser CDP {method} reply channel closed.")),
        Err(_) => return Err(format!("Browser CDP {method} timed out after {timeout_secs}s.")),
    };
    if raw.trim().is_empty() {
        Ok(serde_json::json!({}))
    } else {
        serde_json::from_str::<serde_json::Value>(&raw)
            .map_err(|e| format!("Invalid JSON from WebView2 CDP {method}: {e}"))
    }
}

async fn dispatch_cdp_key_spec(spec: &CdpKeySpec) -> Result<(), String> {
    let mut down = serde_json::json!({
        "type": if spec.text.is_some() && (spec.modifiers & (1 | 2 | 4)) == 0 {
            "keyDown"
        } else {
            "rawKeyDown"
        },
        "key": spec.key,
        "modifiers": spec.modifiers,
    });
    if !spec.code.is_empty() {
        down["code"] = serde_json::Value::String(spec.code.clone());
    }
    if spec.windows_vk > 0 {
        down["windowsVirtualKeyCode"] = serde_json::json!(spec.windows_vk);
        down["nativeVirtualKeyCode"] = serde_json::json!(spec.windows_vk);
    }
    if let Some(ref t) = spec.text
        && (spec.modifiers & (1 | 2 | 4)) == 0
    {
        down["text"] = serde_json::Value::String(t.clone());
        down["unmodifiedText"] = serde_json::Value::String(t.clone());
    }
    cdp_call_async("Input.dispatchKeyEvent", down, 5).await?;

    let mut up = serde_json::json!({
        "type": "keyUp",
        "key": spec.key,
        "modifiers": spec.modifiers,
    });
    if !spec.code.is_empty() {
        up["code"] = serde_json::Value::String(spec.code.clone());
    }
    if spec.windows_vk > 0 {
        up["windowsVirtualKeyCode"] = serde_json::json!(spec.windows_vk);
        up["nativeVirtualKeyCode"] = serde_json::json!(spec.windows_vk);
    }
    cdp_call_async("Input.dispatchKeyEvent", up, 5).await?;
    Ok(())
}

async fn query_viewport_dims() -> Option<(f64, f64, String, String)> {
    let v = eval_rpc_async(
        "return { vw: Math.max(1, window.innerWidth || 0), vh: Math.max(1, window.innerHeight || 0), url: location.href, title: document.title || '' };".into(),
        4,
    )
    .await
    .ok()?;
    let vw = v.get("vw").and_then(|n| n.as_f64()).filter(|&n| n > 0.0)?;
    let vh = v.get("vh").and_then(|n| n.as_f64()).filter(|&n| n > 0.0)?;
    let url = v.get("url").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let title = v.get("title").and_then(|s| s.as_str()).unwrap_or("").to_string();
    Some((vw, vh, url, title))
}

async fn eval_rpc_async(script: String, timeout_secs: u64) -> Result<serde_json::Value, String> {
    let req_id = uuid::Uuid::new_v4().simple().to_string();
    let (tx, rx) = oneshot::channel();
    lock_recover(pending_rpc()).insert(req_id.clone(), tx);
    let Some(proxy) = host_proxy() else {
        lock_recover(pending_rpc()).remove(&req_id);
        return Err("Built-in browser host thread is unavailable.".into());
    };
    if proxy
        .send_event(HostCmd::EvalRpc {
            req_id: req_id.clone(),
            script,
        })
        .is_err()
    {
        lock_recover(pending_rpc()).remove(&req_id);
        return Err("Failed to dispatch script to built-in browser host.".into());
    }
    match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err("Browser RPC channel closed before returning a result.".into()),
        Err(_) => {
            lock_recover(pending_rpc()).remove(&req_id);
            Err(format!("Built-in browser script timed out after {timeout_secs}s."))
        }
    }
}

const DOM_HELPERS_JS: &str = r#"
function __walk(root, sel, out, depth) {
  if (!root || depth > 6) return;
  try {
    var hits = root.querySelectorAll(sel);
    for (var i = 0; i < hits.length; i++) out.push(hits[i]);
  } catch(_) {}
  try {
    var walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
    var n, seen = 0;
    while ((n = walker.nextNode()) && seen < 5000) {
      seen++;
      if (n.shadowRoot) __walk(n.shadowRoot, sel, out, depth + 1);
    }
  } catch(_) {}
}
function __isVisible(el) {
  if (!el || el.nodeType !== 1) return false;
  try {
    if (el.closest && el.closest('[aria-hidden="true"]')) return false;
    var st = window.getComputedStyle(el);
    if (!st || st.display === 'none' || st.visibility === 'hidden' || st.pointerEvents === 'none') return false;
    if (parseFloat(st.opacity || '1') <= 0.05) return false;
    var r = el.getBoundingClientRect();
    return r.width >= 4 && r.height >= 4;
  } catch(_) { return false; }
}
function __labelOf(el) {
  if (!el) return '';
  var tag = (el.tagName || '').toLowerCase();
  var clean = function(s){ return String(s || '').replace(/\s+/g, ' ').trim(); };
  if (tag === 'input' || tag === 'textarea' || tag === 'select') {
    if (el.id) {
      try {
        var lbl = document.querySelector('label[for="' + CSS.escape(el.id) + '"]');
        if (lbl) { var t = clean(lbl.innerText || lbl.textContent); if (t) return t.slice(0, 90); }
      } catch(_) {}
    }
    var wrap = el.closest && el.closest('label');
    if (wrap) {
      var wt = clean(wrap.innerText || wrap.textContent);
      if (wt && wt.length <= 90) return wt;
    }
    var al = clean(el.getAttribute && (el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('name')));
    if (al) return al.slice(0, 90);
    return clean(el.type || tag);
  }
  var txt = clean(el.innerText || el.textContent);
  var aria = clean(el.getAttribute && (el.getAttribute('aria-label') || el.getAttribute('title')));
  if (txt.length <= 1 && aria) txt = aria;
  if (!txt) txt = clean(el.value);
  if (!txt && el.querySelector) {
    var img = el.querySelector('img[alt]');
    if (img) txt = clean(img.getAttribute('alt'));
  }
  return txt.slice(0, 90);
}
function __shortHref(href) {
  if (!href) return '';
  var s = String(href).trim();
  if (!s || s === '#' || s.toLowerCase().indexOf('javascript:') === 0) return '';
  try {
    var u = new URL(s, location.href);
    if (u.href === location.href || u.href === location.href + '#') return '';
    ['utm_source','utm_medium','utm_campaign','utm_term','utm_content','fbclid','gclid','mc_cid','mc_eid'].forEach(function(k){ u.searchParams.delete(k); });
    var out = (u.origin === location.origin) ? (u.pathname + u.search + u.hash) : (u.host + u.pathname + u.search);
    if (out.length > 68) out = out.slice(0, 65) + '...';
    return out;
  } catch(_) {
    return s.slice(0, 68);
  }
}
function __normHref(href) {
  if (!href) return '';
  try {
    var u = new URL(href, location.href);
    ['utm_source','utm_medium','utm_campaign','utm_term','utm_content','fbclid','gclid'].forEach(function(k){ u.searchParams.delete(k); });
    return (u.origin + u.pathname.replace(/\/+$/, '') + u.search + u.hash).toLowerCase();
  } catch(_) { return String(href).toLowerCase(); }
}
function __isAdOrNoise(el, href, txt) {
  var h = String(href || '').toLowerCase();
  if (h && /(?:\/out2?\/|\/clickout\/|\/go\/|doubleclick\.net|googlesyndication\.com|googleadservices\.com|adservice\.google|taboola\.com|outbrain\.com|criteo\.|amazon-adsystem\.|adnxs\.com)/.test(h)) {
    return true;
  }
  try {
    if (el.closest && el.closest('ins.adsbygoogle,[id*="google_ads"],[class*="adsbygoogle"],[data-ad],[data-ad-slot],[class*="betting" i],[class*="bookmaker" i],[class*="odds" i]')) {
      return true;
    }
  } catch(_) {}
  if (/^go to /i.test(txt) && /\/out/.test(h)) return true;
  return false;
}
function __cssSel(el) {
  if (!el || el.nodeType !== 1) return '';
  if (el.id) return '#' + CSS.escape(el.id);
  var parts = [], node = el;
  while (node && node.nodeType === 1 && node.tagName !== 'BODY' && parts.length < 5) {
    var p = node.tagName.toLowerCase();
    if (node.id) { parts.unshift('#' + CSS.escape(node.id)); break; }
    var name = node.getAttribute && node.getAttribute('name');
    if (name) p += '[name=' + JSON.stringify(name) + ']';
    else {
      var parent = node.parentElement;
      if (parent) {
        var sibs = Array.prototype.filter.call(parent.children, function(c){ return c.tagName === node.tagName; });
        if (sibs.length > 1) p += ':nth-of-type(' + (sibs.indexOf(node) + 1) + ')';
      }
    }
    parts.unshift(p);
    node = node.parentElement;
  }
  return parts.join(' > ').slice(0, 180);
}
"#;

pub(crate) fn snapshot_script(
    max_text: usize,
    max_elems: usize,
    filter: Option<&str>,
    include_selectors: bool,
) -> String {
    let filter_json = serde_json::to_string(&filter).unwrap_or_else(|_| "null".into());
    let body = r#"
var maxText = __MAX_TEXT__;
var maxElems = __MAX_ELEMS__;
var filterRaw = __FILTER_JSON__;
var includeSelectors = __INCLUDE_SELECTORS__;
var filterTerms = filterRaw ? String(filterRaw).toLowerCase().trim().split(/\s+/).filter(Boolean) : [];
var hasFilter = filterTerms.length > 0;

var oldIdx = [];
__walk(document, '[data-gestu-idx]', oldIdx, 0);
for (var oi = 0; oi < oldIdx.length; oi++) oldIdx[oi].removeAttribute('data-gestu-idx');

var vh = window.innerHeight || 600;
var vw = window.innerWidth || 900;

var modalNodes = [];
__walk(document, '[role="dialog"],[aria-modal="true"],#onetrust-banner-sdk,#CybotCookiebotDialog,[id*="sp_message_container"],[class*="cookie-banner" i],[class*="consent" i]', modalNodes, 0);
var activeModals = [];
for (var mi = 0; mi < modalNodes.length; mi++) {
  var mn = modalNodes[mi];
  if (!__isVisible(mn)) continue;
  var mr = mn.getBoundingClientRect();
  if (mr.width >= 160 && mr.height >= 50 && mr.bottom > 0 && mr.top < vh) {
    if (mn.querySelector('button,a[href],[role="button"]')) activeModals.push(mn);
  }
}
function __inModal(el) {
  for (var i = 0; i < activeModals.length; i++) {
    if (activeModals[i].contains(el)) return true;
  }
  return false;
}

var q = 'a[href],button,input:not([type=hidden]),textarea,select,[role=button],[role=link],[role=textbox],[role=searchbox],[role=combobox],[role=tab],[role=menuitem],[role=checkbox],[role=radio],[role=switch],[contenteditable=true],summary';
var rawNodes = [];
__walk(document, q, rawNodes, 0);

var filteredNoise = 0;
var totalInteractive = 0;
var hrefBest = Object.create(null);
var candidates = [];

for (var i = 0; i < rawNodes.length; i++) {
  var el = rawNodes[i];
  if (!__isVisible(el)) continue;
  var tag = el.tagName.toLowerCase();
  var role = (el.getAttribute('role') || '').toLowerCase();
  var isInput = (tag === 'input' || tag === 'textarea' || tag === 'select' || el.isContentEditable || role === 'textbox' || role === 'searchbox' || role === 'combobox');
  var txt = __labelOf(el);
  var href = (tag === 'a' && el.href) ? String(el.href) : '';
  totalInteractive++;

  var hay = (txt + ' ' + href + ' ' + (el.getAttribute('placeholder') || '') + ' ' + (el.getAttribute('name') || '') + ' ' + role + ' ' + tag).toLowerCase();
  var matchesFilter = hasFilter && filterTerms.every(function(t){ return hay.indexOf(t) !== -1; });
  if (hasFilter && !matchesFilter) continue;

  if (!hasFilter) {
    if (__isAdOrNoise(el, href, txt)) { filteredNoise++; continue; }
    if (!isInput && !txt) { filteredNoise++; continue; }
  }

  var rect = el.getBoundingClientRect();
  var inView = rect.bottom > 0 && rect.top < vh && rect.right > 0 && rect.left < vw;
  var inModal = __inModal(el);
  var inMain = !!(el.closest && el.closest('main,[role="main"],article'));
  var inFooter = !!(el.closest && el.closest('footer'));
  var isSearch = isInput && (
    el.type === 'search' || role === 'searchbox' ||
    /search|query|\bq\b/i.test((el.name || '') + ' ' + (el.placeholder || '') + ' ' + (el.getAttribute('aria-label') || ''))
  );

  var cand = {
    el: el, tag: tag, role: role, isInput: isInput, isSearch: isSearch,
    txt: txt, href: href, shortHref: __shortHref(href),
    inView: inView, inModal: inModal, inMain: inMain, inFooter: inFooter,
    top: rect.top, domOrder: i
  };

  if (tag === 'a' && href) {
    var nh = __normHref(href);
    var score = (inView ? 40 : 0) + (inModal ? 50 : 0) + (txt.length >= 3 && !/^[\d.,:%+-]+$/.test(txt) ? 20 : 0) + Math.min(txt.length, 30);
    cand._score = score;
    if (hrefBest[nh]) {
      filteredNoise++;
      if (score > hrefBest[nh]._score) {
        hrefBest[nh]._dropped = true;
        hrefBest[nh] = cand;
        candidates.push(cand);
      }
      continue;
    }
    hrefBest[nh] = cand;
  }
  candidates.push(cand);
}

candidates = candidates.filter(function(c){ return !c._dropped; });

var chosen = [];
if (hasFilter) {
  candidates.sort(function(a, b){
    if (a.inView !== b.inView) return a.inView ? -1 : 1;
    return a.domOrder - b.domOrder;
  });
  chosen = candidates.slice(0, maxElems);
} else {
  var bModal = [], bView = [], bSearch = [], bMain = [], bOther = [];
  for (var ci = 0; ci < candidates.length; ci++) {
    var c = candidates[ci];
    if (c.inModal) bModal.push(c);
    else if (c.inView) bView.push(c);
    else if (c.isSearch) bSearch.push(c);
    else if (c.inMain && !c.inFooter) bMain.push(c);
    else if (!c.inFooter) bOther.push(c);
  }
  var ordered = bModal.slice(0, 8).concat(bView, bSearch.slice(0, 4), bMain, bOther);
  var seenEl = new Set();
  for (var oi2 = 0; oi2 < ordered.length && chosen.length < maxElems; oi2++) {
    if (!seenEl.has(ordered[oi2].el)) {
      seenEl.add(ordered[oi2].el);
      chosen.push(ordered[oi2]);
    }
  }
}

var elemLines = [];
var selectorsMap = includeSelectors ? {} : null;
for (var k = 0; k < chosen.length; k++) {
  var item = chosen[k];
  var idx = k + 1;
  item.el.setAttribute('data-gestu-idx', String(idx));
  if (selectorsMap) selectorsMap[String(idx)] = __cssSel(item.el);

  var kind = item.tag === 'a' ? 'link'
    : (item.tag === 'input' ? ('input[' + (item.el.type || 'text') + ']')
    : (item.role && item.tag !== 'button' ? item.role : item.tag));

  var line = '[' + idx + '] ' + kind;
  if (item.txt) line += ' "' + item.txt.replace(/"/g, "'") + '"';
  if (item.isInput) {
    if (item.el.type !== 'password' && item.el.value !== undefined && String(item.el.value).trim()) {
      line += ' val="' + String(item.el.value).trim().slice(0, 40).replace(/"/g, "'") + '"';
    }
    if (item.el.type === 'checkbox' || item.el.type === 'radio') {
      line += item.el.checked ? ' [checked]' : ' [unchecked]';
    }
    if (item.tag === 'select' && item.el.options) {
      var opts = [];
      for (var opi = 0; opi < Math.min(item.el.options.length, 6); opi++) {
        opts.push(String(item.el.options[opi].text || '').trim().slice(0, 20));
      }
      if (opts.length) line += ' [' + opts.join('|') + (item.el.options.length > 6 ? '|...' : '') + ']';
    }
  } else if (item.shortHref) {
    line += ' -> ' + item.shortHref;
  }
  if (item.inModal) line += ' [modal]';
  else if (!item.inView) line += (item.top < 0 ? ' (above)' : ' (below)');
  elemLines.push(line);
}

var mainRoot = document.querySelector('main,[role="main"],article');
var textRoot = (mainRoot && (mainRoot.innerText || '').trim().length >= 250) ? mainRoot : document.body;
var rawStr = textRoot ? (textRoot.innerText || textRoot.textContent || '') : '';
var rawLines = rawStr.split(/\r?\n/);
var cleanLines = [];
var prevLine = '';
for (var li = 0; li < rawLines.length; li++) {
  var ln = rawLines[li].replace(/\t+/g, ' | ').replace(/[ \u00a0]{2,}/g, ' ').trim();
  if (!ln) continue;
  if (/^(Individuals must be 19\+|Gambling can be addictive|Eligible iGames|Opt out of all regulated online gambling|Update privacy preferences)/i.test(ln)) continue;
  if (ln === prevLine) continue;
  cleanLines.push(ln);
  prevLine = ln;
}

var textOut = '';
if (hasFilter) {
  var matchedSet = Object.create(null);
  var outL = [];
  for (var fi = 0; fi < cleanLines.length; fi++) {
    var low = cleanLines[fi].toLowerCase();
    if (filterTerms.every(function(t){ return low.indexOf(t) !== -1; })) {
      for (var d = Math.max(0, fi - 1); d <= Math.min(cleanLines.length - 1, fi + 1); d++) {
        if (!matchedSet[d]) { matchedSet[d] = true; outL.push(cleanLines[d]); }
      }
    }
  }
  textOut = outL.join('\n').slice(0, maxText);
} else {
  var joined = cleanLines.join('\n');
  textOut = joined.slice(0, maxText);
}
var textTruncated = !hasFilter && cleanLines.join('\n').length > maxText;

var scrollY = Math.round(window.scrollY || 0);
var maxY = Math.max(0, Math.round((document.documentElement.scrollHeight || 0) - vh));
var scrollPct = maxY > 0 ? Math.min(100, Math.round(100 * scrollY / maxY)) : 100;
var hasMoreBelow = maxY > 0 && scrollY < maxY - 40;

var blk = window.__gestuBlocked || { popups: 0, overlays: 0, dialogs: 0, adNodes: 0 };
var blkTotal = (blk.popups || 0) + (blk.overlays || 0) + (blk.dialogs || 0) + (blk.adNodes || 0);
var headerLines = [
  'URL: ' + location.href,
  'Title: ' + (document.title || '(untitled)'),
  'Viewport: ' + scrollPct + '% (y=' + scrollY + '/' + maxY + (hasMoreBelow ? ', more below' : ', bottom') + ') | Interactive: ' + chosen.length + ' shown (' + totalInteractive + ' total' + (filteredNoise > 0 ? ', ' + filteredNoise + ' ads/dupes filtered' : '') + ')' + (blkTotal > 0 ? ' | Blocked: ' + blkTotal + ' popups/ads' : '') + (hasFilter ? ' | Filter: "' + filterRaw + '"' : '')
];
if (activeModals.length > 0 && !hasFilter) {
  headerLines.push('MODAL DETECTED: A popup/consent overlay is visible — click its [modal] button if it blocks the page.');
}

var view = headerLines.join('\n')
  + '\n\nELEMENTS (use index with browser_click / browser_type):\n'
  + (elemLines.length ? elemLines.join('\n') : '(no matching interactive elements — try browser_scroll or remove filter)')
  + '\n\nPAGE TEXT' + (textTruncated ? ' (truncated; use browser_snapshot(filter=...) or browser_scroll)' : '') + ':\n'
  + (textOut || '(no matching text)');

var errs = (window.__gestuConsoleErrors || []).filter(function(e){ return e && e.level !== 'warn'; }).slice(-5);
var res = {
  success: true,
  url: location.href,
  title: document.title || '',
  readyState: document.readyState,
  scroll_pct: scrollPct,
  has_more_below: hasMoreBelow,
  element_count: chosen.length,
  view: view
};
if (selectorsMap) res.selectors = selectorsMap;
if (errs.length) res.console_errors = errs;
return res;
"#
    .replace("__MAX_TEXT__", &max_text.to_string())
    .replace("__MAX_ELEMS__", &max_elems.to_string())
    .replace("__FILTER_JSON__", &filter_json)
    .replace("__INCLUDE_SELECTORS__", if include_selectors { "true" } else { "false" });
    format!("{DOM_HELPERS_JS}\n{body}")
}

pub(crate) fn click_script(index: Option<usize>, selector: Option<&str>, text: Option<&str>) -> String {
    let idx_json = serde_json::to_string(&index).unwrap_or_else(|_| "null".into());
    let sel_json = serde_json::to_string(&selector).unwrap_or_else(|_| "null".into());
    let txt_json = serde_json::to_string(&text).unwrap_or_else(|_| "null".into());
    let body = r#"
var idx = __IDX_JSON__, sel = __SEL_JSON__, txt = __TXT_JSON__;
var el = null;
if (idx !== null) {
  var byIdx = [];
  __walk(document, '[data-gestu-idx="' + idx + '"]', byIdx, 0);
  if (byIdx.length) el = byIdx[0];
}
if (!el && sel) {
  var bySel = [];
  __walk(document, sel, bySel, 0);
  el = bySel.find(__isVisible) || bySel[0] || null;
}
if (!el && txt) {
  var needle = txt.toLowerCase().trim();
  var cands = [];
  __walk(document, 'a[href],button,input[type=submit],input[type=button],[role=button],[role=link],[role=tab],[role=menuitem],summary,label', cands, 0);
  var vis = cands.filter(__isVisible);
  var vh = window.innerHeight || 600;
  var scoreCand = function(c) {
    var l = __labelOf(c).toLowerCase();
    if (!l) return 0;
    var r = c.getBoundingClientRect();
    var inView = (r.bottom > 0 && r.top < vh) ? 5 : 0;
    if (l === needle) return 100 + inView;
    if (l.indexOf(needle) === 0) return 80 + inView;
    if (l.indexOf(needle) !== -1) return 60 + inView;
    return 0;
  };
  var bestScore = 0;
  for (var i = 0; i < vis.length; i++) {
    var sc = scoreCand(vis[i]);
    if (sc > bestScore) { bestScore = sc; el = vis[i]; }
  }
  if (!el) {
    var allIdx = [];
    __walk(document, '[data-gestu-idx]', allIdx, 0);
    for (var j = 0; j < allIdx.length; j++) {
      var sc2 = scoreCand(allIdx[j]);
      if (sc2 > bestScore) { bestScore = sc2; el = allIdx[j]; }
    }
  }
}
if (el && el.closest) {
  var clickable = el.closest('a[href],button,input[type=submit],input[type=button],[role=button],[role=link],[role=tab],summary,label');
  if (clickable) el = clickable;
}
if (!el) {
  var hints = [];
  var tagged = [];
  __walk(document, '[data-gestu-idx]', tagged, 0);
  var needle2 = txt ? txt.toLowerCase().trim() : '';
  tagged.sort(function(a, b) {
    if (!needle2) return Number(a.getAttribute('data-gestu-idx')) - Number(b.getAttribute('data-gestu-idx'));
    var al = __labelOf(a).toLowerCase(), bl = __labelOf(b).toLowerCase();
    var am = al.indexOf(needle2.slice(0, 4)) !== -1 ? 1 : 0;
    var bm = bl.indexOf(needle2.slice(0, 4)) !== -1 ? 1 : 0;
    return bm - am;
  });
  for (var hi = 0; hi < Math.min(tagged.length, 6); hi++) {
    var h = tagged[hi];
    hints.push('[' + h.getAttribute('data-gestu-idx') + '] ' + h.tagName.toLowerCase() + ' "' + __labelOf(h) + '"');
  }
  return {
    success: false,
    error: 'Element not found in current DOM. Call browser_snapshot (or browser_snapshot(filter=...)) to refresh indices.',
    nearby_elements: hints
  };
}
el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
if (typeof el.focus === 'function') el.focus();
var beforeUrl = location.href;
var tag = el.tagName.toLowerCase();
var href = el.href ? String(el.href) : null;
var navigating = false;
if (tag === 'a' && href && !/^javascript:/i.test(href)) {
  try {
    var u = new URL(href, beforeUrl);
    var sameBase = (u.origin + u.pathname + u.search) === (location.origin + location.pathname + location.search);
    if (!sameBase) navigating = true;
  } catch(_) {}
} else if ((tag === 'button' || tag === 'input') && (el.type === 'submit') && el.form) {
  navigating = true;
}
var evOpts = { bubbles: true, cancelable: true, view: window };
el.dispatchEvent(new PointerEvent('pointerdown', evOpts));
el.dispatchEvent(new MouseEvent('mousedown', evOpts));
el.dispatchEvent(new PointerEvent('pointerup', evOpts));
el.dispatchEvent(new MouseEvent('mouseup', evOpts));
el.click();
return {
  success: true,
  clicked_tag: tag,
  clicked_text: __labelOf(el),
  href: __shortHref(href),
  before_url: beforeUrl,
  navigating: navigating
};
"#
    .replace("__IDX_JSON__", &idx_json)
    .replace("__SEL_JSON__", &sel_json)
    .replace("__TXT_JSON__", &txt_json);
    format!("{DOM_HELPERS_JS}\n{body}")
}

pub(crate) fn type_script(
    index: Option<usize>,
    selector: Option<&str>,
    label: Option<&str>,
    text: Option<&str>,
    clear: bool,
    submit: bool,
    press_key: Option<&str>,
) -> String {
    let idx_json = serde_json::to_string(&index).unwrap_or_else(|_| "null".into());
    let sel_json = serde_json::to_string(&selector).unwrap_or_else(|_| "null".into());
    let lbl_json = serde_json::to_string(&label).unwrap_or_else(|_| "null".into());
    let txt_json = serde_json::to_string(&text).unwrap_or_else(|_| "null".into());
    let key_json = serde_json::to_string(&press_key).unwrap_or_else(|_| "null".into());
    let body = r#"
var idx = __IDX_JSON__, sel = __SEL_JSON__, lbl = __LBL_JSON__, text = __TXT_JSON__, clear = __CLEAR__, submit = __SUBMIT__, pressKey = __KEY_JSON__;
var el = null;
var editableSel = 'input:not([type=hidden]):not([type=submit]):not([type=button]):not([type=checkbox]):not([type=radio]),textarea,select,[contenteditable=true],[role=textbox],[role=searchbox],[role=combobox]';
if (idx !== null) {
  var byIdx = [];
  __walk(document, '[data-gestu-idx="' + idx + '"]', byIdx, 0);
  if (byIdx.length) el = byIdx[0];
}
if (!el && sel) {
  var bySel = [];
  __walk(document, sel, bySel, 0);
  el = bySel.find(__isVisible) || bySel[0] || null;
}
if (!el && lbl) {
  var needle = lbl.toLowerCase().trim();
  var inputs = [];
  __walk(document, editableSel, inputs, 0);
  var visIn = inputs.filter(__isVisible);
  el = visIn.find(function(c){ return __labelOf(c).toLowerCase() === needle; })
    || visIn.find(function(c){ return (__labelOf(c) + ' ' + (c.placeholder || '') + ' ' + (c.name || '')).toLowerCase().indexOf(needle) !== -1; })
    || null;
}
if (!el && idx === null && !sel && !lbl) {
  var ae = document.activeElement;
  if (ae && ae !== document.body && (ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA' || ae.tagName === 'SELECT' || ae.isContentEditable)) {
    el = ae;
  } else if (pressKey === 'Escape') {
    el = document.activeElement || document.body;
  } else {
    var allIn = [];
    __walk(document, editableSel, allIn, 0);
    var visAll = allIn.filter(__isVisible);
    el = visAll.find(function(c){ return c.type === 'search' || c.getAttribute('role') === 'searchbox' || /search|query|\bq\b/i.test((c.name||'')+' '+(c.placeholder||'')+' '+(c.getAttribute('aria-label')||'')); })
      || (visAll.length === 1 ? visAll[0] : null);
  }
}
if (!el) {
  var visInputs = [];
  __walk(document, editableSel, visInputs, 0);
  var hints = visInputs.filter(__isVisible).slice(0, 6).map(function(c){
    var g = c.getAttribute('data-gestu-idx');
    return (g ? '[' + g + '] ' : '') + c.tagName.toLowerCase() + (c.type ? '[' + c.type + ']' : '') + ' "' + __labelOf(c) + '"';
  });
  return {
    success: false,
    error: 'Input element not found. Pass index from browser_snapshot or label matching one of visible_inputs.',
    visible_inputs: hints
  };
}
if (el !== document.body) {
  el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
  if (typeof el.focus === 'function') el.focus();
}
var tag = (el.tagName || '').toLowerCase();
var selectOptions = null;
if (text !== null) {
  if (tag === 'select') {
    var want = text.trim().toLowerCase();
    var matched = false;
    for (var i = 0; i < el.options.length; i++) {
      var opt = el.options[i];
      if (opt.value === text || opt.text.trim().toLowerCase() === want || opt.text.trim().toLowerCase().indexOf(want) !== -1) {
        el.value = opt.value; matched = true; break;
      }
    }
    if (!matched) {
      el.value = text;
      selectOptions = Array.prototype.slice.call(el.options, 0, 12).map(function(o){ return o.text.trim(); });
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  } else if (el.isContentEditable) {
    el.textContent = clear ? text : (el.textContent || '') + text;
    el.dispatchEvent(new InputEvent('input', { bubbles: true, data: text, inputType: 'insertText' }));
  } else {
    var nextVal = clear ? text : String(el.value || '') + text;
    var proto = tag === 'textarea' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
    var desc = Object.getOwnPropertyDescriptor(proto, 'value');
    if (desc && typeof desc.set === 'function') desc.set.call(el, nextVal);
    else el.value = nextVal;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  }
}
var keyCodes = { Enter: 13, Escape: 27, Tab: 9, ArrowDown: 40, ArrowUp: 38 };
function __fireKey(k) {
  var kc = keyCodes[k] || 0;
  el.dispatchEvent(new KeyboardEvent('keydown', { key: k, code: k, keyCode: kc, which: kc, bubbles: true, cancelable: true }));
  if (k === 'Enter') el.dispatchEvent(new KeyboardEvent('keypress', { key: k, code: k, keyCode: kc, which: kc, bubbles: true, cancelable: true }));
  el.dispatchEvent(new KeyboardEvent('keyup', { key: k, code: k, keyCode: kc, which: kc, bubbles: true }));
}
var submitted = false;
if (pressKey) {
  __fireKey(pressKey);
  if (pressKey === 'Enter') submit = true;
}
if (submit) {
  if (!pressKey || pressKey !== 'Enter') __fireKey('Enter');
  if (el.form) {
    if (typeof el.form.requestSubmit === 'function') el.form.requestSubmit();
    else el.form.submit();
  }
  submitted = true;
}
var res = {
  success: true,
  tag: tag,
  label: __labelOf(el),
  value_len: String(el.value !== undefined ? el.value : (el.textContent || '')).length,
  submitted: submitted,
  navigating: submitted,
  url: location.href
};
if (selectOptions) res.available_options = selectOptions;
return res;
"#
    .replace("__IDX_JSON__", &idx_json)
    .replace("__SEL_JSON__", &sel_json)
    .replace("__LBL_JSON__", &lbl_json)
    .replace("__TXT_JSON__", &txt_json)
    .replace("__CLEAR__", if clear { "true" } else { "false" })
    .replace("__SUBMIT__", if submit { "true" } else { "false" })
    .replace("__KEY_JSON__", &key_json);
    format!("{DOM_HELPERS_JS}\n{body}")
}

pub(crate) fn scroll_script(direction: &str, amount: i32, index: Option<usize>, selector: Option<&str>) -> String {
    let dir_json = serde_json::to_string(direction).unwrap_or_else(|_| "\"down\"".into());
    let idx_json = serde_json::to_string(&index).unwrap_or_else(|_| "null".into());
    let sel_json = serde_json::to_string(&selector).unwrap_or_else(|_| "null".into());
    let body = r#"
var dir = __DIR_JSON__, amount = __AMOUNT__, idx = __IDX_JSON__, sel = __SEL_JSON__;
var target = null;
if (idx !== null) {
  var byIdx = [];
  __walk(document, '[data-gestu-idx="' + idx + '"]', byIdx, 0);
  if (byIdx.length) target = byIdx[0];
}
if (!target && sel) {
  var bySel = [];
  __walk(document, sel, bySel, 0);
  if (bySel.length) target = bySel[0];
}
if (target) {
  target.scrollIntoView({ block: 'center', behavior: 'instant' });
} else if (dir === 'top') {
  window.scrollTo(0, 0);
} else if (dir === 'bottom') {
  window.scrollTo(0, document.documentElement.scrollHeight || document.body.scrollHeight || 0);
} else if (dir === 'up') {
  window.scrollBy(0, -Math.abs(amount));
} else {
  window.scrollBy(0, Math.abs(amount));
}
return {
  success: true,
  url: location.href,
  scroll_y: Math.round(window.scrollY || 0)
};
"#
    .replace("__DIR_JSON__", &dir_json)
    .replace("__AMOUNT__", &amount.to_string())
    .replace("__IDX_JSON__", &idx_json)
    .replace("__SEL_JSON__", &sel_json);
    format!("{DOM_HELPERS_JS}\n{body}")
}

async fn snapshot_with_retry(
    max_text: usize,
    max_elems: usize,
    filter: Option<&str>,
    include_selectors: bool,
) -> Result<serde_json::Value, String> {
    let script = snapshot_script(max_text, max_elems, filter, include_selectors);
    match eval_rpc_async(script.clone(), 10).await {
        Ok(v) => Ok(v),
        Err(_) => {
            // A page navigation may have destroyed the JS execution context mid-call; wait briefly
            // and retry once on the settled document.
            tokio::time::sleep(Duration::from_millis(650)).await;
            eval_rpc_async(script, 10).await
        }
    }
}

async fn wait_for_settle_after_action(
    load_rx: Option<oneshot::Receiver<String>>,
    likely_navigating: bool,
    settle_ms: u64,
) {
    if let Some(rx) = load_rx {
        let wait_window = if likely_navigating {
            Duration::from_millis(6_000)
        } else {
            Duration::from_millis(550)
        };
        let _ = tokio::time::timeout(wait_window, rx).await;
    } else if likely_navigating {
        tokio::time::sleep(Duration::from_millis(1_000)).await;
    }
    if settle_ms > 0 {
        tokio::time::sleep(Duration::from_millis(settle_ms)).await;
    }
    // Wait briefly if document is still mid-load (e.g. a JS handler started navigation after click).
    let ready_poll = r#"
var deadline = Date.now() + 2500;
while (document.readyState === 'loading' && Date.now() < deadline) {
  await new Promise(function(r){ setTimeout(r, 120); });
}
return document.readyState;
"#
    .to_string();
    let _ = eval_rpc_async(ready_poll, 4).await;
}

pub(crate) fn eval_user_script(expression: &str) -> String {
    let trimmed = expression.trim();
    // If the caller passed a statement block with `return`, run as body; otherwise evaluate as
    // expression (falling back to statement body if syntax differs).
    if trimmed.contains("return ") || trimmed.contains("return;") || trimmed.ends_with(';') {
        format!(
            "var __v = await (async function(){{\n{trimmed}\n}})();\n\
             return {{ success: true, result: __v === undefined ? null : __v, url: location.href, console_errors: (window.__gestuConsoleErrors || []).slice(-10) }};"
        )
    } else {
        format!(
            "var __v = await (async function(){{ return ({trimmed}); }})().catch(async function(){{ return await (async function(){{\n{trimmed}\n}})(); }});\n\
             return {{ success: true, result: __v === undefined ? null : __v, url: location.href, console_errors: (window.__gestuConsoleErrors || []).slice(-10) }};"
        )
    }
}

fn capture_hwnd_jpeg(hwnd_raw: isize, out_dir: &std::path::Path) -> Result<(PathBuf, u32, u32), String> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let hwnd = HWND(hwnd_raw as _);
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return Err("Failed to query built-in browser window rect.".into());
        }
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);

        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let hbm = CreateCompatibleBitmap(hdc_screen, w, h);
        let old = SelectObject(hdc_mem, hbm.into());

        // PW_RENDERFULLCONTENT (0x2) captures DirectComposition / Chromium WebView2 content.
        let mut captured = PrintWindow(hwnd, hdc_mem, PRINT_WINDOW_FLAGS(2)).as_bool();
        if !captured {
            captured = BitBlt(
                hdc_mem,
                0,
                0,
                w,
                h,
                Some(hdc_screen),
                rect.left,
                rect.top,
                SRCCOPY,
            )
            .is_ok();
        }

        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = if captured {
            GetDIBits(
                hdc_mem,
                hbm,
                0,
                h as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut bi,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };

        // Fallback to screen BitBlt if PrintWindow returned an all-zero surface.
        let all_zero = bgra.iter().take(4096).all(|&b| b == 0)
            && bgra.iter().skip(bgra.len() / 2).take(4096).all(|&b| b == 0);
        if lines == 0 || all_zero {
            let _ = BitBlt(
                hdc_mem,
                0,
                0,
                w,
                h,
                Some(hdc_screen),
                rect.left,
                rect.top,
                SRCCOPY,
            );
            let _ = GetDIBits(
                hdc_mem,
                hbm,
                0,
                h as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut bi,
                DIB_RGB_COLORS,
            );
        }

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm.into());
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
        for px in bgra.chunks_exact(4) {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
        let img = image::RgbImage::from_raw(w as u32, h as u32, rgb)
            .ok_or_else(|| "Failed to construct RGB image from browser capture.".to_string())?;
        let mut dyn_img = image::DynamicImage::ImageRgb8(img);
        if w > 1280 || h > 1280 {
            dyn_img = dyn_img.resize(1280, 1280, image::imageops::FilterType::Triangle);
        }
        let final_w = dyn_img.width();
        let final_h = dyn_img.height();
        let filename = format!("browser_{}.jpg", chrono::Utc::now().timestamp_millis());
        let out_path = out_dir.join(filename);
        dyn_img
            .save_with_format(&out_path, image::ImageFormat::Jpeg)
            .map_err(|e| format!("Failed to save browser screenshot: {e}"))?;
        Ok((out_path, final_w, final_h))
    }
}

/// Live desktop implementation of [`gestu_tools::browser::BrowserDriver`] that routes seamlessly
/// between Gestu's built-in WebView2 browser and Google Chrome Debug Mode (CDP) based on Settings.
pub struct DesktopBrowserDriver {
    settings: gestu_storage::settings::AppSettings,
    data_dir: PathBuf,
}

impl DesktopBrowserDriver {
    pub fn new(settings: gestu_storage::settings::AppSettings, data_dir: PathBuf) -> Self {
        Self { settings, data_dir }
    }

    fn use_chrome_cdp(&self) -> bool {
        self.settings.browser_engine() == "chrome_cdp"
    }
}

impl gestu_tools::browser::BrowserDriver for DesktopBrowserDriver {
    fn navigate(&self, url: &str, wait_ms: u64) -> gestu_tools::browser::BrowserFuture {
        let raw = url.to_string();
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::navigate(&settings, &data_dir, &raw, wait_ms).await
            });
        }
        Box::pin(async move {
            let Some(normalized) = normalize_address(&raw) else {
                return Err(format!("Blocked or invalid URL '{raw}' (only http/https/localhost/about:blank allowed)."));
            };
            AGENT_ACTIVE.store(true, Ordering::SeqCst);
            SUPPRESSED.store(false, Ordering::SeqCst);
            REPORT_BLOCK_LOGGED.store(false, Ordering::SeqCst);

            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread could not be started.".into());
            };
            proxy
                .send_event(HostCmd::AgentEnsureOpen {
                    url: Some(normalized.clone()),
                    load_tx: Some(tx),
                    behind_owner: true,
                })
                .map_err(|_| "Failed to send navigate command to built-in browser.".to_string())?;

            let _loaded_url = tokio::time::timeout(Duration::from_secs(7), rx).await;
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            snapshot_with_retry(2_200, 35, None, false).await
        })
    }

    fn history_action(&self, action: &str, wait_ms: u64) -> gestu_tools::browser::BrowserFuture {
        let act = action.to_string();
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::history_action(&settings, &data_dir, &act, wait_ms).await
            });
        }
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread is unavailable.".into());
            };
            proxy
                .send_event(HostCmd::AgentHistory {
                    action: act,
                    load_tx: tx,
                })
                .map_err(|_| "Failed to send history command to built-in browser.".to_string())?;
            let _ = tokio::time::timeout(Duration::from_secs(7), rx).await;
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            snapshot_with_retry(2_200, 35, None, false).await
        })
    }

    fn snapshot(
        &self,
        max_text_chars: usize,
        max_elements: usize,
        filter: Option<String>,
        include_selectors: bool,
    ) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::snapshot(
                    &settings,
                    &data_dir,
                    max_text_chars,
                    max_elements,
                    filter,
                    include_selectors,
                )
                .await
            });
        }
        Box::pin(async move {
            snapshot_with_retry(max_text_chars, max_elements, filter.as_deref(), include_selectors)
                .await
        })
    }

    fn click(
        &self,
        index: Option<usize>,
        selector: Option<String>,
        text: Option<String>,
    ) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::click(&settings, &data_dir, index, selector, text).await
            });
        }
        Box::pin(async move {
            // Register PageLoaded waiter BEFORE firing the click so full link/form navigations
            // are awaited cleanly instead of snapshotting the stale outgoing document.
            let load_rx = if let Some(proxy) = host_proxy() {
                let (tx, rx) = oneshot::channel();
                let _ = proxy.send_event(HostCmd::RegisterLoadWaiter(tx));
                Some(rx)
            } else {
                None
            };

            let click_out = eval_rpc_async(
                click_script(index, selector.as_deref(), text.as_deref()),
                10,
            )
            .await;

            match click_out {
                Ok(click_res) => {
                    if click_res.get("success").and_then(|v| v.as_bool()) == Some(false) {
                        return Ok(click_res);
                    }
                    let navigating = click_res
                        .get("navigating")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    wait_for_settle_after_action(load_rx, navigating, 350).await;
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
                    match snapshot_with_retry(2_200, 35, None, false).await {
                        Ok(mut s) => {
                            if let Some(obj) = s.as_object_mut() {
                                obj.insert("clicked".into(), serde_json::Value::String(summary));
                            }
                            Ok(s)
                        }
                        Err(_) => Ok(click_res),
                    }
                }
                Err(_) => {
                    // Clicking an anchor/submit can destroy the old JS execution context before the
                    // IPC reply arrives; wait for the new page to finish loading and snapshot it.
                    wait_for_settle_after_action(load_rx, true, 350).await;
                    snapshot_with_retry(2_200, 35, None, false).await
                }
            }
        })
    }

    fn click_at(
        &self,
        action: gestu_tools::browser::BrowserPointerAction,
    ) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::click_at(&settings, &data_dir, action).await
            });
        }
        Box::pin(async move {
            let mut metrics = *lock_recover(&LAST_CAPTURE_METRICS);
            if metrics.is_none()
                && let Some((vw, vh, _, _)) = query_viewport_dims().await
            {
                let m = CaptureMetrics {
                    image_w: vw,
                    image_h: vh,
                    viewport_w: vw,
                    viewport_h: vh,
                };
                *lock_recover(&LAST_CAPTURE_METRICS) = Some(m);
                metrics = Some(m);
            }

            let (css_x, css_y) =
                resolve_browser_css_coords(action.x, action.y, &action.coord_space, metrics);
            let drag_end = match (action.end_x, action.end_y) {
                (Some(ex), Some(ey)) => Some(resolve_browser_css_coords(
                    ex,
                    ey,
                    &action.coord_space,
                    metrics,
                )),
                _ => None,
            };

            let load_rx = if !action.hover_only {
                host_proxy().map(|proxy| {
                    let (tx, rx) = oneshot::channel();
                    let _ = proxy.send_event(HostCmd::RegisterLoadWaiter(tx));
                    rx
                })
            } else {
                None
            };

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

            // Dispatch genuine Chromium input events via WebView2 CDP — NEVER touches OS cursor or focus.
            cdp_call_async(
                "Input.dispatchMouseEvent",
                serde_json::json!({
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
                cdp_call_async(
                    "Input.dispatchMouseEvent",
                    serde_json::json!({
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
                    let t = (step as f64) / (DRAG_STEPS as f64);
                    let mx = css_x + (end_css_x - css_x) * t;
                    let my = css_y + (end_css_y - css_y) * t;
                    cdp_call_async(
                        "Input.dispatchMouseEvent",
                        serde_json::json!({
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
                cdp_call_async(
                    "Input.dispatchMouseEvent",
                    serde_json::json!({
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
                    cdp_call_async(
                        "Input.dispatchMouseEvent",
                        serde_json::json!({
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
                    cdp_call_async(
                        "Input.dispatchMouseEvent",
                        serde_json::json!({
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

            if !action.hover_only {
                wait_for_settle_after_action(load_rx, false, 240).await;
            } else {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }

            let probe = eval_rpc_async(
                format!(
                    "var el = document.elementFromPoint({css_x}, {css_y}); \
                     var sel = window.getSelection ? String(window.getSelection() || '').trim().slice(0, 1200) : ''; \
                     return {{ tag: el ? el.tagName.toLowerCase() : null, selected_text: sel }};"
                ),
                4,
            )
            .await
            .ok();

            let mut snap = snapshot_with_retry(2_200, 35, None, false)
                .await
                .unwrap_or_else(|_| serde_json::json!({ "success": true, "url": current_url() }));
            if let Some(obj) = snap.as_object_mut() {
                obj.insert("input_method".into(), serde_json::Value::String("cdp".into()));
                obj.insert(
                    "pointer".into(),
                    serde_json::json!({
                        "x": action.x,
                        "y": action.y,
                        "css_x": css_x,
                        "css_y": css_y,
                        "end_css": drag_end.map(|(ex, ey)| serde_json::json!({ "x": ex, "y": ey })),
                        "coord_space": action.coord_space,
                        "button": button,
                        "double": action.double,
                        "hover_only": action.hover_only,
                        "target_tag": probe.as_ref().and_then(|p| p.get("tag")).cloned().unwrap_or(serde_json::Value::Null),
                    }),
                );
                if let Some(sel) = probe
                    .as_ref()
                    .and_then(|p| p.get("selected_text"))
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                {
                    obj.insert("selected_text".into(), serde_json::Value::String(sel.to_string()));
                }
            }
            Ok(snap)
        })
    }

    fn type_text(
        &self,
        index: Option<usize>,
        selector: Option<String>,
        label: Option<String>,
        text: Option<String>,
        clear: bool,
        submit: bool,
        press_key: Option<String>,
    ) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::type_text(
                    &settings, &data_dir, index, selector, label, text, clear, submit, press_key,
                )
                .await
            });
        }
        Box::pin(async move {
            let will_submit = submit || press_key.as_deref() == Some("Enter");
            let load_rx = if will_submit {
                host_proxy().map(|proxy| {
                    let (tx, rx) = oneshot::channel();
                    let _ = proxy.send_event(HostCmd::RegisterLoadWaiter(tx));
                    rx
                })
            } else {
                None
            };

            let has_explicit_dom_target = index.is_some() || selector.is_some() || label.is_some();
            let wants_cdp_key = press_key.as_deref().is_some_and(|k| {
                k.contains('+')
                    || !matches!(
                        k,
                        "Enter" | "Escape" | "Tab" | "ArrowDown" | "ArrowUp"
                    )
            });

            if !has_explicit_dom_target && wants_cdp_key {
                // Direct in-browser keyboard shortcut / canvas hotkey via WebView2 CDP — zero OS focus steal.
                if let Some(ref t) = text
                    && !t.is_empty()
                {
                    cdp_call_async("Input.insertText", serde_json::json!({ "text": t }), 5).await?;
                }
                if let Some(ref k) = press_key
                    && let Some(spec) = parse_cdp_key_spec(k)
                {
                    dispatch_cdp_key_spec(&spec).await?;
                }
                if submit && press_key.as_deref() != Some("Enter")
                    && let Some(spec) = parse_cdp_key_spec("Enter")
                {
                    dispatch_cdp_key_spec(&spec).await?;
                }
                wait_for_settle_after_action(load_rx, will_submit, 240).await;
                let mut snap = snapshot_with_retry(1_800, 30, None, false)
                    .await
                    .unwrap_or_else(|_| serde_json::json!({ "success": true, "url": current_url() }));
                if let Some(obj) = snap.as_object_mut() {
                    obj.insert("typed_ok".into(), serde_json::Value::Bool(true));
                    obj.insert("input_method".into(), serde_json::Value::String("cdp".into()));
                }
                return Ok(snap);
            }

            let type_out = eval_rpc_async(
                type_script(
                    index,
                    selector.as_deref(),
                    label.as_deref(),
                    text.as_deref(),
                    clear,
                    submit,
                    press_key.as_deref(),
                ),
                10,
            )
            .await;

            match type_out {
                Ok(res) => {
                    if res.get("success").and_then(|v| v.as_bool()) == Some(false) {
                        // When no explicit DOM target was given (e.g. canvas game or custom rich
                        // editor already focused by `browser_click(x, y)`), fall back seamlessly
                        // to native WebView2 CDP keyboard input without touching OS keyboard focus.
                        if !has_explicit_dom_target {
                            if let Some(ref t) = text
                                && !t.is_empty()
                            {
                                cdp_call_async(
                                    "Input.insertText",
                                    serde_json::json!({ "text": t }),
                                    5,
                                )
                                .await?;
                            }
                            if let Some(ref k) = press_key
                                && let Some(spec) = parse_cdp_key_spec(k)
                            {
                                dispatch_cdp_key_spec(&spec).await?;
                            }
                            if submit && press_key.as_deref() != Some("Enter")
                                && let Some(spec) = parse_cdp_key_spec("Enter")
                            {
                                dispatch_cdp_key_spec(&spec).await?;
                            }
                            wait_for_settle_after_action(load_rx, will_submit, 240).await;
                            let mut snap = snapshot_with_retry(1_800, 30, None, false)
                                .await
                                .unwrap_or_else(|_| {
                                    serde_json::json!({ "success": true, "url": current_url() })
                                });
                            if let Some(obj) = snap.as_object_mut() {
                                obj.insert("typed_ok".into(), serde_json::Value::Bool(true));
                                obj.insert(
                                    "input_method".into(),
                                    serde_json::Value::String("cdp".into()),
                                );
                            }
                            return Ok(snap);
                        }
                        return Ok(res);
                    }
                    if wants_cdp_key
                        && let Some(ref k) = press_key
                        && let Some(spec) = parse_cdp_key_spec(k)
                    {
                        let _ = dispatch_cdp_key_spec(&spec).await;
                    }
                    if will_submit {
                        wait_for_settle_after_action(load_rx, true, 400).await;
                        if let Ok(mut snap) = snapshot_with_retry(2_200, 35, None, false).await {
                            if let Some(obj) = snap.as_object_mut() {
                                obj.insert("typed_ok".into(), serde_json::Value::Bool(true));
                            }
                            return Ok(snap);
                        }
                    } else {
                        // Brief pause so live search/autocomplete dropdowns render, then return a
                        // tight refreshed view so the model can immediately click a suggestion.
                        tokio::time::sleep(Duration::from_millis(280)).await;
                        if let Ok(mut snap) = snapshot_with_retry(1_200, 30, None, false).await {
                            if let Some(obj) = snap.as_object_mut() {
                                obj.insert("typed_ok".into(), serde_json::Value::Bool(true));
                                if let Some(opts) = res.get("available_options") {
                                    obj.insert("available_options".into(), opts.clone());
                                }
                            }
                            return Ok(snap);
                        }
                    }
                    Ok(res)
                }
                Err(_) if will_submit => {
                    wait_for_settle_after_action(load_rx, true, 400).await;
                    snapshot_with_retry(2_200, 35, None, false).await
                }
                Err(e) => Err(e),
            }
        })
    }

    fn scroll(
        &self,
        direction: String,
        amount: i32,
        index: Option<usize>,
        selector: Option<String>,
    ) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::scroll(&settings, &data_dir, direction, amount, index, selector)
                    .await
            });
        }
        Box::pin(async move {
            let _ = eval_rpc_async(
                scroll_script(&direction, amount, index, selector.as_deref()),
                10,
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(220)).await;
            let mut snap = snapshot_with_retry(2_000, 35, None, false).await?;
            if let Some(obj) = snap.as_object_mut() {
                obj.insert("scrolled".into(), serde_json::Value::String(direction));
            }
            Ok(snap)
        })
    }

    fn eval_js(&self, expression: String) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::eval_js(&settings, &data_dir, expression).await
            });
        }
        Box::pin(async move { eval_rpc_async(eval_user_script(&expression), 15).await })
    }

    fn screenshot(&self, out_dir: PathBuf) -> gestu_tools::browser::BrowserFuture {
        self.screenshot_with_options(out_dir, None, false)
    }

    fn screenshot_with_options(
        &self,
        out_dir: PathBuf,
        region: Option<gestu_tools::browser::BrowserScreenshotRegion>,
        grid_overlay: bool,
    ) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::screenshot_with_options(
                    &settings,
                    &data_dir,
                    out_dir,
                    region,
                    grid_overlay,
                )
                .await
            });
        }
        let (overview_max_dim, overview_quality) = self.settings.vision_overview_spec();
        Box::pin(async move {
            let vp = query_viewport_dims().await;
            let metrics = *lock_recover(&LAST_CAPTURE_METRICS);

            let (cdp_params, clip_info) = if let Some(ref reg) = region {
                let (vw, vh) = vp
                    .as_ref()
                    .map(|(w, h, _, _)| (*w, *h))
                    .or_else(|| metrics.map(|m| (m.viewport_w, m.viewport_h)))
                    .unwrap_or((1280.0, 800.0));
                let (scale_x, scale_y) = if reg.coord_space.eq_ignore_ascii_case("screenshot")
                    && let Some(m) = metrics
                    && m.image_w > 0.0
                    && m.image_h > 0.0
                {
                    (m.viewport_w / m.image_w, m.viewport_h / m.image_h)
                } else {
                    (1.0, 1.0)
                };
                let cw = (reg.width * scale_x).clamp(24.0, vw.max(24.0));
                let ch = (reg.height * scale_y).clamp(24.0, vh.max(24.0));
                let raw_x = if reg.centered {
                    reg.x * scale_x - cw * 0.5
                } else {
                    reg.x * scale_x
                };
                let raw_y = if reg.centered {
                    reg.y * scale_y - ch * 0.5
                } else {
                    reg.y * scale_y
                };
                let cx = raw_x.clamp(0.0, (vw - cw).max(0.0));
                let cy = raw_y.clamp(0.0, (vh - ch).max(0.0));
                let z = reg.zoom.clamp(1.0, 4.0);
                (
                    serde_json::json!({
                        "format": "jpeg",
                        "quality": 90,
                        "clip": { "x": cx, "y": cy, "width": cw, "height": ch, "scale": z }
                    }),
                    Some((cx, cy, cw, ch, z)),
                )
            } else {
                (
                    serde_json::json!({ "format": "jpeg", "quality": overview_quality }),
                    None,
                )
            };

            // Preferred path: WebView2 CDP `Page.captureScreenshot` captures the EXACT CSS
            // viewport (or Hi-DPI clipped zoom box) with zero occlusion and zero OS mouse steal.
            if let Ok(cdp_res) = cdp_call_async("Page.captureScreenshot", cdp_params, 8).await
                && let Some(b64) = cdp_res.get("data").and_then(|v| v.as_str())
                && !b64.is_empty()
            {
                use base64::Engine as _;
                if let Ok(raw_bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
                    && let Ok(mut dyn_img) = image::load_from_memory(&raw_bytes)
                {
                    let orig_w = dyn_img.width();
                    let orig_h = dyn_img.height();
                    let max_dim = if clip_info.is_some() {
                        1280
                    } else {
                        overview_max_dim
                    };
                    if orig_w > max_dim || orig_h > max_dim {
                        dyn_img = dyn_img.resize(
                            max_dim,
                            max_dim,
                            image::imageops::FilterType::Triangle,
                        );
                    }
                    let final_w = dyn_img.width();
                    let final_h = dyn_img.height();
                    let (vw, vh, url, title) = vp.clone().unwrap_or((
                        final_w as f64,
                        final_h as f64,
                        current_url(),
                        String::new(),
                    ));
                    let mut rgb = dyn_img.to_rgb8();
                    if grid_overlay {
                        let (ox, oy, sw, sh) = clip_info
                            .map(|(cx, cy, cw, ch, _)| (cx, cy, cw, ch))
                            .unwrap_or((0.0, 0.0, vw, vh));
                        gestu_tools::browser::draw_coordinate_grid(&mut rgb, ox, oy, sw, sh);
                    }
                    if std::fs::create_dir_all(&out_dir).is_ok() {
                        let prefix = if clip_info.is_some() { "browser_zoom" } else { "browser" };
                        let out_path = out_dir.join(format!(
                            "{prefix}_{}.jpg",
                            chrono::Utc::now().timestamp_millis()
                        ));
                        let saved = std::fs::File::create(&out_path).ok().and_then(|mut f| {
                            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(
                                &mut f,
                                if clip_info.is_some() {
                                    90
                                } else {
                                    overview_quality
                                },
                            );
                            enc.encode_image(&rgb).ok()
                        });
                        if saved.is_some() {
                            if clip_info.is_none() {
                                *lock_recover(&LAST_CAPTURE_METRICS) = Some(CaptureMetrics {
                                    image_w: final_w as f64,
                                    image_h: final_h as f64,
                                    viewport_w: vw,
                                    viewport_h: vh,
                                });
                            }
                            let mut out = serde_json::json!({
                                "success": true,
                                "path": out_path.display().to_string(),
                                "_inline_image_path": out_path.display().to_string(),
                                "width": final_w,
                                "height": final_h,
                                "viewport_width": vw.round() as u32,
                                "viewport_height": vh.round() as u32,
                                "scale_x": vw / (final_w.max(1) as f64),
                                "scale_y": vh / (final_h.max(1) as f64),
                                "url": url,
                                "title": title,
                                "grid_overlay": grid_overlay,
                                "capture_method": "cdp",
                            });
                            if let Some((cx, cy, cw, ch, z)) = clip_info
                                && let Some(obj) = out.as_object_mut()
                            {
                                obj.insert("zoomed".into(), serde_json::json!(true));
                                obj.insert("clip_x".into(), serde_json::json!(cx.round() as u32));
                                obj.insert("clip_y".into(), serde_json::json!(cy.round() as u32));
                                obj.insert("clip_width".into(), serde_json::json!(cw.round() as u32));
                                obj.insert("clip_height".into(), serde_json::json!(ch.round() as u32));
                                obj.insert("zoom_scale".into(), serde_json::json!(z));
                                obj.insert(
                                    "note".into(),
                                    serde_json::json!(format!(
                                        "Hi-DPI {z:.1}x zoomed viewport crop x={}..{}, y={}..{}. Grid labels are exact CSS viewport coordinates for browser_click(coord_space='viewport').",
                                        cx.round() as u32,
                                        (cx + cw).round() as u32,
                                        cy.round() as u32,
                                        (cy + ch).round() as u32
                                    )),
                                );
                            }
                            return Ok(out);
                        }
                    }
                }
            }

            // Fallback: HWND PrintWindow capture (updates LAST_CAPTURE_METRICS too).
            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread is unavailable.".into());
            };
            proxy
                .send_event(HostCmd::CaptureScreenshot {
                    out_dir,
                    reply_tx: tx,
                })
                .map_err(|_| "Failed to request browser screenshot.".to_string())?;
            let mut val = match tokio::time::timeout(Duration::from_secs(10), rx).await {
                Ok(Ok(res)) => res?,
                Ok(Err(_)) => return Err("Browser screenshot reply channel closed.".into()),
                Err(_) => return Err("Timed out waiting for browser screenshot.".into()),
            };
            if let Some(obj) = val.as_object_mut() {
                let iw = obj.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let ih = obj.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if let Some((vw, vh, _, title)) = vp {
                    if iw > 0.0 && ih > 0.0 {
                        *lock_recover(&LAST_CAPTURE_METRICS) = Some(CaptureMetrics {
                            image_w: iw,
                            image_h: ih,
                            viewport_w: vw,
                            viewport_h: vh,
                        });
                        obj.insert("viewport_width".into(), serde_json::json!(vw.round() as u32));
                        obj.insert("viewport_height".into(), serde_json::json!(vh.round() as u32));
                        obj.insert("scale_x".into(), serde_json::json!(vw / iw));
                        obj.insert("scale_y".into(), serde_json::json!(vh / ih));
                    }
                    if !title.is_empty() {
                        obj.insert("title".into(), serde_json::Value::String(title));
                    }
                }
                obj.insert("capture_method".into(), serde_json::Value::String("hwnd".into()));
            }
            Ok(val)
        })
    }

    fn manage_tabs(
        &self,
        action: &str,
        url: Option<String>,
        tab_id: Option<String>,
        index: Option<usize>,
    ) -> gestu_tools::browser::BrowserFuture {
        let act = action.to_string();
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::manage_tabs(&settings, &data_dir, &act, url, tab_id, index).await
            });
        }
        Box::pin(async move {
            let cur = current_url();
            Ok(serde_json::json!({
                "success": true,
                "browser_engine": "webview2",
                "action": act,
                "tab_count": 1,
                "tabs": [{ "index": 1, "id": "webview2-main", "url": cur, "active": true }],
                "note": "Built-in WebView2 uses a single persistent tab. Switch to Google Chrome Debug Mode in Settings -> Integrations -> Browser Automation (or type /chrome) for multi-tab Chrome CDP control."
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_bare_host_localhost_and_scheme_less() {
        assert_eq!(
            normalize_address("example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            normalize_address("example.com/docs?q=1").as_deref(),
            Some("https://example.com/docs?q=1")
        );
        assert_eq!(
            normalize_address("localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            normalize_address("127.0.0.1:8080/api").as_deref(),
            Some("http://127.0.0.1:8080/api")
        );
        assert_eq!(
            normalize_address("example.com:8443/docs").as_deref(),
            Some("https://example.com:8443/docs")
        );
        assert_eq!(
            normalize_address("http://localhost:8080/app").as_deref(),
            Some("http://localhost:8080/app")
        );
        assert_eq!(
            normalize_address("  https://example.com/a  ").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(normalize_address("about:blank").as_deref(), Some("about:blank"));
    }

    #[test]
    fn normalize_spaces_become_search_and_bad_schemes_rejected() {
        let q = normalize_address("gestu windows rs").expect("search url");
        assert!(q.starts_with("https://duckduckgo.com/?q=gestu+"), "got {q}");
        assert_eq!(normalize_address(""), None);
        assert_eq!(normalize_address("   "), None);
        assert_eq!(normalize_address("file:///C:/Windows/win.ini"), None);
        assert_eq!(normalize_address("javascript:alert(1)"), None);
        assert_eq!(normalize_address("data:text/html,<p>x</p>"), None);
        assert_eq!(normalize_address("vbscript:msgbox(1)"), None);
        assert_eq!(normalize_address("ftp://example.com/f"), None);
        assert_eq!(normalize_address("about:settings"), None);
    }

    #[test]
    fn navigation_allowlist_http_https_about_only() {
        assert!(is_allowed_navigation("https://example.com/x"));
        assert!(is_allowed_navigation("http://localhost:3000"));
        assert!(is_allowed_navigation("HTTP://127.0.0.1:8080/a"));
        assert!(is_allowed_navigation("about:blank"));
    assert!(!is_allowed_navigation("about:settings"));
    assert!(!is_allowed_navigation("about:config"));
        assert!(!is_allowed_navigation("file:///C:/boot.ini"));
        assert!(!is_allowed_navigation("javascript:alert(1)"));
        assert!(!is_allowed_navigation("data:text/html;base64,SGVsbG8="));
        assert!(!is_allowed_navigation("vbscript:x"));
        assert!(!is_allowed_navigation("https://"));
        assert!(!is_allowed_navigation("https://exa mple.com"));
        assert!(!is_allowed_navigation(""));
        assert!(!is_allowed_navigation("blob:https://example.com/id"));
    }

    #[test]
    fn history_push_back_forward_and_branch_prunes_forward() {
        let mut h = History::new();
        h.commit("https://a.example");
        h.commit("https://b.example");
        h.commit("https://c.example");
        assert_eq!(h.current.as_deref(), Some("https://c.example"));
        assert!(h.can_go_back());
        assert!(!h.can_go_forward());
        // Re-committing the current URL is a no-op (reload / dedupe).
        h.commit("https://c.example");
        assert_eq!(h.back.len(), 2);

        assert_eq!(h.apply_back().as_deref(), Some("https://b.example"));
        assert_eq!(h.apply_back().as_deref(), Some("https://a.example"));
        assert_eq!(h.apply_back(), None);
        assert!(h.can_go_forward());
        assert_eq!(h.apply_forward().as_deref(), Some("https://b.example"));

        // Navigating elsewhere from the middle prunes the forward stack.
        h.commit("https://d.example");
        assert_eq!(h.current.as_deref(), Some("https://d.example"));
        assert!(!h.can_go_forward());
        assert_eq!(h.back.last().map(String::as_str), Some("https://b.example"));
    }

    #[test]
    fn history_commit_replays_back_forward_tops() {
        let mut h = History::new();
        h.commit("https://a.example");
        h.commit("https://b.example");
        // Page-load-finished for an in-page back replay:
        h.commit("https://a.example");
        assert_eq!(h.current.as_deref(), Some("https://a.example"));
        assert!(h.can_go_forward());
        h.commit("https://b.example");
        assert_eq!(h.current.as_deref(), Some("https://b.example"));
        assert!(!h.can_go_forward());
        assert_eq!(h.back.len(), 1);
    }

    fn pick_json(html: &str) -> String {
        format!(
            r#"{{"selector":"div.card > button.cta","outerHTML":{:?},"text":"  Buy now  ","rect":{{"x":1,"y":2,"width":30,"height":40}}}}"#,
            html
        )
    }

    #[test]
    fn parse_pick_truncates_char_safely() {
        let long_html = format!("<p>{}</p>", "é".repeat(600));
        let pick = parse_pick(&pick_json(&long_html)).expect("pick");
        assert_eq!(pick.selector, "div.card > button.cta");
        assert_eq!(pick.text, "Buy now");
        assert_eq!(pick.rect, Some((1, 2, 30, 40)));
        // 500 chars + ellipsis, and never split mid-char.
        assert_eq!(pick.outer_html.chars().count(), 501);
        assert!(pick.outer_html.ends_with('\u{2026}'));
        assert!(parse_pick("{}").is_none());
        assert!(parse_pick("not json").is_none());
        assert!(parse_pick(r#"{"selector":"  "}"#).is_none());
    }

    #[test]
    fn pick_prompt_layman_prefix_append_or_replace() {
        let pick = BrowserPick {
            selector: "button.cta".into(),
            outer_html: "<button class=\"cta\">Buy</button>".into(),
            text: "Buy".into(),
            rect: None,
        };
        // Empty prompt: the block replaces it.
        assert_eq!(
            format_pick_prompt("", &pick),
            "Selected element: button.cta\n<button class=\"cta\">Buy</button>\nBuy"
        );
        assert!(format_pick_prompt("   \n", &pick).starts_with("Selected element:"));
        // Non-empty prompt: kept, block appended after a blank line.
        assert_eq!(
            format_pick_prompt("Fix the header\n", &pick),
            "Fix the header\n\nSelected element: button.cta\n<button class=\"cta\">Buy</button>\nBuy"
        );
        // No text line when the pick carried no visible text.
        let bare = BrowserPick {
            selector: "img.hero".into(),
            outer_html: "<img class=\"hero\">".into(),
            text: String::new(),
            rect: None,
        };
        assert_eq!(
            format_pick_prompt("", &bare),
            "Selected element: img.hero\n<img class=\"hero\">"
        );
    }

    #[test]
    fn pop_geometry_offsets_clamps_and_min_size() {
        // Normal: plain (+48, +48) offset, size untouched.
        assert_eq!(
            pop_geometry((100, 100), (800, 600)),
            ((148, 148), (800, 600))
        );
        // Right-edge clamp: 1548 + 800 > 1920 -> x = 1920-800-16.
        assert_eq!(
            pop_geometry((1500, 100), (800, 600)),
            ((1104, 148), (800, 600))
        );
        // Bottom-edge clamp: 848 + 600 > 1080 -> y = 1080-600-16.
        assert_eq!(
            pop_geometry((100, 800), (800, 600)),
            ((148, 464), (800, 600))
        );
        // Both edges at once.
        assert_eq!(
            pop_geometry((1500, 800), (800, 600)),
            ((1104, 464), (800, 600))
        );
        // Exact fit is not clamped (strict >).
        assert_eq!(
            pop_geometry((1072, 432), (800, 600)),
            ((1120, 480), (800, 600))
        );
        // Min-size clamp 640x480 (also from negative sizes).
        assert_eq!(
            pop_geometry((100, 100), (100, 50)),
            ((148, 148), (640, 480))
        );
        assert_eq!(
            pop_geometry((0, 0), (-5, -5)),
            ((48, 48), (640, 480))
        );
    }

    #[test]
    fn pop_geometry_negative_origin_secondary_monitor_sane() {
        // Pane on a monitor left of primary: offset only, no snap-back.
        assert_eq!(
            pop_geometry((-1280, 0), (800, 600)),
            ((-1232, 48), (800, 600))
        );
        assert_eq!(
            pop_geometry((-1920, -200), (1024, 768)),
            ((-1872, -152), (1024, 768))
        );
        // Absurd width from a negative origin still clamps sanely to 0.
        assert_eq!(
            pop_geometry((-1280, 0), (3200, 600)),
            ((0, 48), (3200, 600))
        );
    }

    #[test]
    fn popup_and_ad_blocker_filters_ad_domains_and_clickouts_without_touching_normal_sites() {
        assert!(is_blocked_ad_or_popup_url("https://doubleclick.net/pixel"));
        assert!(is_blocked_ad_or_popup_url("https://securepubads.g.doubleclick.net/tag/js/gpt.js"));
        assert!(is_blocked_ad_or_popup_url("https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"));
        assert!(is_blocked_ad_or_popup_url("https://popads.net/pop.js"));
        assert!(is_blocked_ad_or_popup_url("https://www.hltv.org/out2/EksbCB4oDS~token"));
        assert!(is_blocked_ad_or_popup_url("https://example.com/clickout/offer-1"));
        assert!(is_blocked_ad_or_popup_url("https://www.google.com/aclk?sa=L&ai=123"));

        // Legitimate sites & localhost dev servers must never be blocked.
        assert!(!is_blocked_ad_or_popup_url("https://www.hltv.org/matches/2400796/natus-vincere-vs-furia"));
        assert!(!is_blocked_ad_or_popup_url("https://github.com/openai/codex"));
        assert!(!is_blocked_ad_or_popup_url("https://duckduckgo.com/?q=rust"));
        assert!(!is_blocked_ad_or_popup_url("http://localhost:3000/out/preview"));
        assert!(!is_blocked_ad_or_popup_url("http://127.0.0.1:8080/out2/local"));
    }

    #[test]
    fn next_popped_state_machine() {
        assert!(next_popped(false, PopCmd::PopOut));
        assert!(next_popped(true, PopCmd::PopOut));
        assert!(!next_popped(true, PopCmd::Dock));
        assert!(!next_popped(false, PopCmd::Dock));
    }

    #[test]
    fn popped_browser_window_detaches_owner_and_stops_owner_polling() {
        // Docked overlays stay owned by the main window and follow its position.
        assert!(should_attach_owner(false));
        assert!(should_poll_owner(true, false));
        assert!(!should_poll_owner(false, false));

        // Popped-out / detached windows MUST be unowned so Windows never locks
        // Gestu Browser above the chat window, and never need owner polling.
        assert!(!should_attach_owner(true));
        assert!(!should_poll_owner(true, true));
        assert!(!should_poll_owner(false, true));
    }

    #[test]
    fn cdp_screenshot_coord_scaling_and_key_parsing() {
        let m = CaptureMetrics {
            image_w: 1280.0,
            image_h: 720.0,
            viewport_w: 1000.0,
            viewport_h: 562.5,
        };
        assert_eq!(resolve_browser_css_coords(640.0, 360.0, "screenshot", Some(m)), (500.0, 281.3));
        assert_eq!(resolve_browser_css_coords(250.0, 120.0, "viewport", Some(m)), (250.0, 120.0));
        // Out-of-bounds coords clamp cleanly inside viewport.
        assert_eq!(resolve_browser_css_coords(5000.0, 5000.0, "screenshot", Some(m)), (999.0, 561.5));

        let ctrl_a = parse_cdp_key_spec("Ctrl+A").unwrap();
        assert_eq!(ctrl_a.key, "a");
        assert_eq!(ctrl_a.code, "KeyA");
        assert_eq!(ctrl_a.windows_vk, 65);
        assert_eq!(ctrl_a.modifiers, 2);
        assert_eq!(ctrl_a.text, None);

        let space = parse_cdp_key_spec("Space").unwrap();
        assert_eq!(space.key, " ");
        assert_eq!(space.code, "Space");
        assert_eq!(space.windows_vk, 32);
        assert_eq!(space.modifiers, 0);
        assert_eq!(space.text.as_deref(), Some(" "));

        let h_key = parse_cdp_key_spec("h").unwrap();
        assert_eq!(h_key.key, "h");
        assert_eq!(h_key.code, "KeyH");
        assert_eq!(h_key.windows_vk, 72);
        assert_eq!(h_key.text.as_deref(), Some("h"));
    }
}
