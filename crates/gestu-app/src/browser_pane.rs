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

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::turn_runtime::{lock_recover};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, Pixels, Window};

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

/// Normalize address-bar text into a navigable URL, or `None` when the
/// text names a forbidden scheme or is empty (the UI treats `None` as
/// "do nothing"). Bare hosts gain `https://`, `localhost[:port]` is
/// allowed, whitespace-bearing or non-host text becomes a DuckDuckGo
/// search, and only `about:blank` survives the `about:` family here
/// (in-page navigation follows [`is_allowed_navigation`] instead).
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
            let url = format!("https://{trimmed}");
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
        let url = format!("https://{trimmed}");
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
    let w = size.0.max(640);
    let h = size.1.max(480);
    let mut x = screen_pane.0.saturating_add(48);
    let mut y = screen_pane.1.saturating_add(48);
    if x.saturating_add(w) > 1920 {
        x = (1920 - w - 16).max(0);
    }
    if y.saturating_add(h) > 1080 {
        y = (1080 - h - 16).max(0);
    }
    ((x, y), (w as u32, h as u32))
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

    /// S4b: undock. Decorations + resizable on, taskbar tab added
    /// (tao 0.38 `WindowExtWindows::set_skip_taskbar` DOES exist at
    /// runtime — ITaskbarList AddTab/DeleteTab — see the S4b report),
    /// window region removed so the full decorated window paints,
    /// geometry from [`pop_geometry`] over the shadow rect, webview
    /// stretched to the full inner size, title set. Returns the
    /// applied (position, size) for logging. Caller guarantees the
    /// popped transition (`next_popped` differs).
    fn pop_out(&mut self) -> ((i32, i32), (u32, u32)) {
        use tao::platform::windows::WindowExtWindows;
        self.window.set_decorations(true);
        self.window.set_resizable(true);
        let _ = self.window.set_skip_taskbar(false);
        clear_region(self.window.hwnd());
        let (pos, size) = pop_geometry(
            self.screen_pane_origin(),
            (self.rect[2], self.rect[3]),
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
        if !self.visible && owner_visible(self.owner) {
            show_noactivate(self.window.hwnd());
            self.visible = true;
        }
        (pos, size)
    }

    /// S4b: re-dock. Decorations + resizable off, taskbar tab removed,
    /// `applied` cleared so the next `place()` re-applies pane
    /// geometry + clip region + show state from the shadow rect.
    /// Does not move/show anything itself.
    fn dock(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        self.popped = false;
        self.window.set_decorations(false);
        self.window.set_resizable(false);
        let _ = self.window.set_skip_taskbar(true);
        self.applied = None;
    }

    /// S4b follow-tick for a popped window: native visibility mirrors
    /// the owner's visible/iconic state, WITHOUT touching `popped`
    /// (visibility here is owner-following, not the docked
    /// show/hide machine) and WITHOUT calling `place()`. When the
    /// owner is visible and our flag already says visible, a
    /// user-driven minimize of the popped window is left alone —
    /// we only ever re-show after WE hid it for the owner.
    fn sync_popped_visibility(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        if owner_visible(self.owner) {
            if !self.visible {
                show_noactivate(self.window.hwnd());
                self.visible = true;
            }
        } else if self.visible {
            hide_window(self.window.hwnd());
            self.visible = false;
        }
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
    let hist = history();
    let cur = current_url_slot();

    event_loop.run_return(move |event, target, control_flow| {
        // S4b: the follow tick also runs while popped-but-hidden
        // (owner iconic) so visibility re-syncs when the owner returns.
        let follow = live.as_ref().is_some_and(|l| l.visible || l.popped);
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
                        && let Some(l) =
                            create_pane(web_ctx.as_mut(), target, &proxy, &p, &desired_url)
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
                                let (pos, size) = l.pop_out();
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
                        let _ = tx.send(UiNotification::BrowserUrlChanged(url));
                    }
                }
                HostCmd::PopOut => match live.as_mut() {
                    Some(l) => {
                        if next_popped(l.popped, PopCmd::PopOut) == l.popped {
                            tracing::info!("browser pop-out ignored: already popped");
                        } else {
                            let (pos, size) = l.pop_out();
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
            },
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
                if let Some(l) = live.as_mut() {
                    if l.popped {
                        // S4b: follow the owner's iconic/visible state
                        // only — never place() a popped window.
                        l.sync_popped_visibility();
                    } else if l.visible {
                        l.place();
                    }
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
) -> Option<Live> {
    use tao::platform::windows::WindowBuilderExtWindows;
    let window = match tao::window::WindowBuilder::new()
        .with_title("Gestu browser")
        .with_decorations(false)
        .with_visible(false)
        .with_focused(false)
        .with_resizable(false)
        .with_owner_window(p.owner)
        .with_skip_taskbar(true)
        .with_undecorated_shadow(false)
        .with_inner_size(tao::dpi::PhysicalSize::new(
            p.rect[2].max(1) as u32,
            p.rect[3].max(1) as u32,
        ))
        .build(target)
    {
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
        .with_devtools(false)
        .with_focused(false)
        .with_navigation_handler(|url| is_allowed_navigation(&url))
        .with_new_window_req_handler(move |url, _| {
            if is_allowed_navigation(&url) {
                let _ = new_win_proxy.send_event(HostCmd::Navigate(url));
            }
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
            Some("https://localhost:3000")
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
    fn next_popped_state_machine() {
        assert!(next_popped(false, PopCmd::PopOut));
        assert!(next_popped(true, PopCmd::PopOut));
        assert!(!next_popped(true, PopCmd::Dock));
        assert!(!next_popped(false, PopCmd::Dock));
    }
}
