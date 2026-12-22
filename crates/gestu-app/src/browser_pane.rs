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

use crate::turn_runtime::lock_recover;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gestu_tools::browser::BrowserTarget;
use gpui_kit::{Bounds, Pixels, Window};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::state::UiNotification;

/// Start page for a project with no stored browser URL (DuckDuckGo,
/// matching the `web_search` tool precedent).
pub const DEFAULT_START_URL: &str = "https://duckduckgo.com";

/// Built-in default profile ID (preserves existing `<data_dir>/browser-webview2` cookies & logins).
pub const DEFAULT_PROFILE_ID: &str = "default";

/// Logical height (px at 1.0x scale) of the top tab/profile/address chrome bar rendered inside
/// the popped-out standalone `Gestu Browser` window (hidden when docked in Projects).
pub const POPPED_CHROME_HEIGHT_PX: u32 = 76;

/// Persisted metadata for an isolated built-in browser profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserProfileRecord {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub is_subagent: bool,
    #[serde(default)]
    pub created_at_ms: i64,
}

/// Live UI/tool snapshot of a single browser profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserProfileInfo {
    pub id: String,
    pub label: String,
    pub is_subagent: bool,
    pub tab_count: usize,
    pub active: bool,
    pub has_disk_data: bool,
}

/// Live UI/tool snapshot of a single open browser tab.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserTabInfo {
    pub id: String,
    pub profile_id: String,
    pub title: String,
    pub url: String,
    pub active: bool,
}

/// Thread-safe snapshot of Gestu's built-in multi-tab, multi-profile browser state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserStateSnapshot {
    pub active_profile_id: String,
    pub active_tab_id: String,
    pub popped: bool,
    pub visible: bool,
    pub profiles: Vec<BrowserProfileInfo>,
    pub tabs: Vec<BrowserTabInfo>,
}

impl Default for BrowserStateSnapshot {
    fn default() -> Self {
        Self {
            active_profile_id: DEFAULT_PROFILE_ID.to_string(),
            active_tab_id: String::new(),
            popped: false,
            visible: false,
            profiles: vec![BrowserProfileInfo {
                id: DEFAULT_PROFILE_ID.to_string(),
                label: "Default".to_string(),
                is_subagent: false,
                tab_count: 0,
                active: true,
                has_disk_data: false,
            }],
            tabs: Vec::new(),
        }
    }
}

/// Normalizes a browser profile ID (`[a-z0-9_-]`, max 48 chars).
pub fn sanitize_profile_id(raw: &str) -> Option<String> {
    gestu_tools::browser::sanitize_browser_profile_id(raw)
}

/// Returns the isolated WebView2 user-data directory for `profile_id`.
/// `"default"` uses `<data_dir>/browser-webview2` so existing logins/cookies stay intact;
/// all other profiles live under `<data_dir>/browser-profiles/<profile_id>`.
pub fn profile_user_data_dir(data_dir: &Path, profile_id: &str) -> PathBuf {
    if profile_id.eq_ignore_ascii_case(DEFAULT_PROFILE_ID) {
        data_dir.join("browser-webview2")
    } else {
        data_dir.join("browser-profiles").join(profile_id)
    }
}

/// Manifest storing named & subagent browser profile labels under `<data_dir>/browser-profiles/profiles.json`.
pub fn profiles_manifest_path(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-profiles").join("profiles.json")
}

fn default_profile_record() -> BrowserProfileRecord {
    BrowserProfileRecord {
        id: DEFAULT_PROFILE_ID.to_string(),
        label: "Default".to_string(),
        is_subagent: false,
        created_at_ms: 0,
    }
}

/// Loads persisted browser profiles (always ensuring `default` is present first, plus discovering
/// any unindexed folders inside `<data_dir>/browser-profiles`).
pub fn load_persisted_profiles(data_dir: &Path) -> Vec<BrowserProfileRecord> {
    let mut out: Vec<BrowserProfileRecord> = vec![default_profile_record()];
    let manifest = profiles_manifest_path(data_dir);
    if let Ok(raw) = std::fs::read_to_string(&manifest)
        && let Ok(records) = serde_json::from_str::<Vec<BrowserProfileRecord>>(&raw)
    {
        for rec in records {
            if let Some(clean) = sanitize_profile_id(&rec.id)
                && clean != DEFAULT_PROFILE_ID
                && !out.iter().any(|p| p.id == clean)
            {
                let label = if rec.label.trim().is_empty() {
                    clean.clone()
                } else {
                    rec.label.trim().to_string()
                };
                out.push(BrowserProfileRecord {
                    is_subagent: rec.is_subagent || clean.starts_with("sub-"),
                    id: clean,
                    label,
                    created_at_ms: rec.created_at_ms,
                });
            }
        }
    }
    let profiles_root = data_dir.join("browser-profiles");
    if let Ok(entries) = std::fs::read_dir(&profiles_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && let Some(clean) = sanitize_profile_id(name)
                && clean != DEFAULT_PROFILE_ID
                && !out.iter().any(|p| p.id == clean)
            {
                let is_sub = clean.starts_with("sub-");
                out.push(BrowserProfileRecord {
                    id: clean.clone(),
                    label: clean,
                    is_subagent: is_sub,
                    created_at_ms: 0,
                });
            }
        }
    }
    out
}

pub fn save_persisted_profiles(data_dir: &Path, profiles: &[BrowserProfileRecord]) {
    let manifest = profiles_manifest_path(data_dir);
    if let Some(parent) = manifest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let non_default: Vec<&BrowserProfileRecord> = profiles
        .iter()
        .filter(|p| p.id != DEFAULT_PROFILE_ID)
        .collect();
    if let Ok(bytes) = serde_json::to_vec_pretty(&non_default) {
        let tmp = manifest.with_extension("json.tmp");
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &manifest);
        } else {
            let _ = std::fs::write(&manifest, &bytes);
        }
    }
}

fn tab_display_title(title: &str, url: &str) -> String {
    let t = title.trim();
    if !t.is_empty() {
        return t.chars().take(48).collect();
    }
    if url.eq_ignore_ascii_case("about:blank") {
        return "New Tab".to_string();
    }
    if let Some(host) = http_host(url) {
        return host.strip_prefix("www.").unwrap_or(host).to_string();
    }
    "Tab".to_string()
}

/// Formats live built-in browser tabs and profiles into a compact ephemeral turn note for the LLM
/// (injected outside the pinned system prompt so KV cache prefixes stay warm).
/// Returns `None` when the browser has no open tabs and only the `default` profile exists.
pub fn format_browser_state_for_snapshot(snap: &BrowserStateSnapshot) -> Option<String> {
    let has_extra_profiles = snap.profiles.iter().any(|p| p.id != DEFAULT_PROFILE_ID);
    if snap.tabs.is_empty() && !has_extra_profiles {
        return None;
    }
    let mut out = String::from("[Built-in Browser State]\n");
    let profile_summary: Vec<String> = snap
        .profiles
        .iter()
        .map(|p| {
            let mut tags = Vec::new();
            if p.active {
                tags.push("active");
            }
            if p.is_subagent {
                tags.push("subagent");
            }
            if tags.is_empty() {
                format!("{} ({} tabs)", p.id, p.tab_count)
            } else {
                format!("{} ({}, {} tabs)", p.id, tags.join(", "), p.tab_count)
            }
        })
        .collect();
    out.push_str(&format!(
        "Active profile: {} | Profiles: {}\n",
        snap.active_profile_id,
        profile_summary.join(", ")
    ));
    let active_prof_tabs: Vec<&BrowserTabInfo> = snap
        .tabs
        .iter()
        .filter(|t| t.profile_id == snap.active_profile_id)
        .collect();
    if !active_prof_tabs.is_empty() {
        out.push_str(&format!(
            "Open tabs in active profile '{}':\n",
            snap.active_profile_id
        ));
        for (idx, t) in active_prof_tabs.iter().enumerate() {
            let mark = if t.active { " (active)" } else { "" };
            out.push_str(&format!(
                "{}. [{}]{} \"{}\" — {}\n",
                idx + 1,
                t.id,
                mark,
                tab_display_title(&t.title, &t.url),
                t.url
            ));
        }
    }
    let other_tabs: Vec<&BrowserTabInfo> = snap
        .tabs
        .iter()
        .filter(|t| t.profile_id != snap.active_profile_id)
        .collect();
    if !other_tabs.is_empty() {
        out.push_str("Open tabs in other profiles:\n");
        for t in other_tabs.iter().take(12) {
            out.push_str(&format!(
                "- [{}] (profile={}) \"{}\" — {}\n",
                t.id,
                t.profile_id,
                tab_display_title(&t.title, &t.url),
                t.url
            ));
        }
    }
    out.push_str(
        "Use browser_tabs(action=\"list\"|\"new\"|\"switch\"|\"close\"|\"list_profiles\"|\"new_profile\"|\"switch_profile\") or pass profile/tab_id on any browser_* tool. Purging profiles requires explicit user approval.",
    );
    Some(out)
}

/// Returns the compact live browser tab/profile note for the model's current turn, if active.
pub fn format_browser_state_for_model() -> Option<String> {
    let snap = snapshot_state();
    format_browser_state_for_snapshot(&snap)
}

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
    let hostport = after.split(['/', '?', '#']).next().unwrap_or_default();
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
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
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
    let hostport = segment.rsplit('@').next().unwrap_or(segment);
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
        let portish = after.split(['/', '?', '#']).next().unwrap_or_default();
        if is_hostlike(before) && !portish.is_empty() && portish.chars().all(|c| c.is_ascii_digit())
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
    let first_segment = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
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
#[derive(Debug, Default, Clone)]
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
#[cfg(test)]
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
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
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
enum ChromeCmd {
    NewTab(Option<String>),
    SwitchTab(String),
    CloseTab(String),
    Navigate(String),
    Back,
    Forward,
    Reload,
    SwitchProfile(String),
    NewProfile { id: String, label: Option<String> },
    PurgeProfile(String),
    Dock,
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
    TabPageLoaded {
        tab_id: String,
        url: String,
    },
    TabTitleChanged {
        tab_id: String,
        title: String,
    },
    /// Allowed `target="_blank"` link opened from a live tab -> create real tab in same profile.
    OpenTabFromLink {
        source_tab_id: String,
        url: String,
    },
    /// User/UI chrome actions (docked GPUI or popped-window HTML chrome).
    UiNewTab {
        url: Option<String>,
        profile: Option<String>,
    },
    UiSwitchTab {
        tab_id: String,
    },
    UiCloseTab {
        tab_id: String,
    },
    UiCreateProfile {
        id: String,
        label: Option<String>,
        switch_to: bool,
    },
    UiSwitchProfile {
        profile_id: String,
    },
    UiPurgeProfile {
        profile_id: String,
    },
    UiPurgeSubagentProfiles,
    ChromeAction(ChromeCmd),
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
        target: BrowserTarget,
        url: Option<String>,
        load_tx: Option<oneshot::Sender<String>>,
        /// When `true` (agent tool calls), open newly shown windows directly
        /// behind the chat window so autonomous browsing never pops over chat.
        behind_owner: bool,
    },
    /// Execute a history navigation (`back`/`forward`/`reload`) and notify `load_tx`.
    AgentHistory {
        target: BrowserTarget,
        action: String,
        load_tx: oneshot::Sender<String>,
    },
    /// Register a one-shot waiter to be notified on the next `TabPageLoaded` event for `target`.
    RegisterLoadWaiter {
        target: BrowserTarget,
        tx: oneshot::Sender<String>,
    },
    /// Execute an async JS snippet inside the targeted WebView2 tab and post the
    /// result back to `PENDING_RPC[req_id]` over the token-authenticated IPC bridge.
    EvalRpc {
        target: BrowserTarget,
        req_id: String,
        script: String,
    },
    /// Capture the live WebView2 HWND into a JPEG inside `out_dir`.
    CaptureScreenshot {
        target: BrowserTarget,
        out_dir: PathBuf,
        reply_tx: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// Invoke a Chromium DevTools Protocol method directly on the targeted WebView2 instance
    /// (`Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`, `Input.insertText`,
    /// `Page.captureScreenshot`) without touching the user's OS mouse cursor or keyboard focus.
    CdpCall {
        target: BrowserTarget,
        method: String,
        params_json: String,
        reply_tx: oneshot::Sender<Result<String, String>>,
    },
    /// Multi-tab management RPC for `browser_tabs` (`list`, `new`, `switch`, `close`).
    AgentManageTabs {
        target: BrowserTarget,
        action: String,
        url: Option<String>,
        tab_id: Option<String>,
        index: Option<usize>,
        reply_tx: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// Profile management RPC for `browser_tabs` (`list`, `new`, `switch`, `purge`, `purge_subagents`).
    AgentManageProfiles {
        action: String,
        profile: Option<String>,
        label: Option<String>,
        reply_tx: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// Close live tabs for `profile` (and optionally delete disk data if explicitly approved).
    CleanupProfile {
        profile: String,
        delete_data: bool,
        reply_tx: oneshot::Sender<Result<serde_json::Value, String>>,
    },
}

static FRAME: Mutex<Option<Placement>> = Mutex::new(None);
static LAST_SENT: Mutex<Option<Placement>> = Mutex::new(None);
static HOST: OnceLock<Mutex<Option<tao::event_loop::EventLoopProxy<HostCmd>>>> = OnceLock::new();
static UI_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<UiNotification>> = OnceLock::new();
static DATA_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
static TOKEN: OnceLock<String> = OnceLock::new();
static HISTORY: OnceLock<Arc<Mutex<History>>> = OnceLock::new();
static CURRENT_URL: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
static BROWSER_STATE: OnceLock<Mutex<BrowserStateSnapshot>> = OnceLock::new();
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

fn pending_rpc()
-> &'static Mutex<HashMap<String, oneshot::Sender<Result<serde_json::Value, String>>>> {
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
        *current_url_slot().lock().unwrap_or_else(|p| p.into_inner()) = u.clone();
    }
    send_host(HostCmd::AgentEnsureOpen {
        target: BrowserTarget::default(),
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

fn browser_state_slot() -> &'static Mutex<BrowserStateSnapshot> {
    BROWSER_STATE.get_or_init(|| Mutex::new(BrowserStateSnapshot::default()))
}

/// Returns the latest snapshot of open built-in browser tabs and isolated user profiles.
/// Safe to call from GPUI render and agent turn prep without blocking the host thread.
pub fn snapshot_state() -> BrowserStateSnapshot {
    let mut snap = lock_recover(browser_state_slot()).clone();
    // Before the WebView2 host thread starts, surface any persisted profiles on disk too.
    if snap.tabs.is_empty()
        && let Some(dir) = DATA_DIR.get()
    {
        let persisted = load_persisted_profiles(dir);
        let mut profiles = Vec::with_capacity(persisted.len());
        for p in persisted {
            let disk = profile_user_data_dir(dir, &p.id).exists();
            profiles.push(BrowserProfileInfo {
                active: p.id == snap.active_profile_id,
                id: p.id,
                label: p.label,
                is_subagent: p.is_subagent,
                tab_count: 0,
                has_disk_data: disk,
            });
        }
        snap.profiles = profiles;
    }
    snap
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
            tracing::info!("browser_pane report() blocked while suppressed (first this episode)");
        }
        return;
    }
    let Some(owner) = owner_hwnd(window) else {
        return;
    };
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
    *current_url_slot().lock().unwrap_or_else(|p| p.into_inner()) = url.clone();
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

/// Opens a new tab in the active profile (or optional `url`), activating it immediately.
pub fn new_tab(url: Option<&str>) {
    let normalized = url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(normalize_address);
    SUPPRESSED.store(false, Ordering::SeqCst);
    REPORT_BLOCK_LOGGED.store(false, Ordering::SeqCst);
    send_host(HostCmd::UiNewTab {
        url: normalized,
        profile: None,
    });
}

/// Activates an open tab by ID (automatically switching profiles if the tab belongs to another profile).
pub fn switch_tab(tab_id: &str) {
    send_host(HostCmd::UiSwitchTab {
        tab_id: tab_id.to_string(),
    });
}

/// Closes an open tab by ID. Closing the last tab in a profile opens a fresh start tab.
pub fn close_tab(tab_id: &str) {
    send_host(HostCmd::UiCloseTab {
        tab_id: tab_id.to_string(),
    });
}

/// Creates a new isolated browser profile (separate WebView2 cookies/storage) and switches to it.
pub fn create_profile(raw_id: &str, label: Option<&str>) -> Result<String, String> {
    let clean = sanitize_profile_id(raw_id)
        .ok_or_else(|| "Profile name must contain letters or digits.".to_string())?;
    if clean == DEFAULT_PROFILE_ID {
        return Err("Profile 'default' already exists.".into());
    }
    let display = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let t = raw_id.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
    send_host(HostCmd::UiCreateProfile {
        id: clean.clone(),
        label: display,
        switch_to: true,
    });
    Ok(clean)
}

/// Switches the visible UI browser to `profile_id` (creating a tab if that profile has none open).
pub fn switch_profile(profile_id: &str) {
    if let Some(clean) = sanitize_profile_id(profile_id) {
        send_host(HostCmd::UiSwitchProfile { profile_id: clean });
    }
}

/// Permanently purges a non-default profile's tabs and on-disk WebView2 cookies/storage.
/// MUST ONLY be invoked after explicit interactive user confirmation in the UI.
pub fn purge_profile_ui(profile_id: &str) {
    if let Some(clean) = sanitize_profile_id(profile_id)
        && clean != DEFAULT_PROFILE_ID
    {
        send_host(HostCmd::UiPurgeProfile { profile_id: clean });
    }
}

/// Permanently purges all ephemeral subagent (`sub-*`) browser profiles' tabs and disk data.
/// MUST ONLY be invoked after explicit interactive user confirmation in the UI.
pub fn purge_subagent_profiles_ui() {
    send_host(HostCmd::UiPurgeSubagentProfiles);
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

struct TabEntry {
    id: String,
    profile_id: String,
    webview: wry::WebView,
    url: String,
    title: String,
    history: History,
}

struct Live {
    window: tao::window::Window,
    chrome_webview: Option<wry::WebView>,
    tabs: Vec<TabEntry>,
    active_profile_id: String,
    active_tab_id: String,
    active_tab_by_profile: HashMap<String, String>,
    next_tab_seq: u64,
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

/// Mutes or unmutes a WebView2 instance at the Chromium engine level via `ICoreWebView2_8::SetIsMuted`.
/// Silences HTML5 `<audio>`/`<video>`, Web Audio API, and cross-origin iframes immediately.
fn set_webview_muted(webview: &wry::WebView, muted: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8;
    use windows::core::Interface as _;
    use wry::WebViewExtWindows as _;
    let ctrl = webview.controller();
    if let Ok(core) = unsafe { ctrl.CoreWebView2() }
        && let Ok(core8) = core.cast::<ICoreWebView2_8>()
    {
        let _ = unsafe { core8.SetIsMuted(muted) };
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
    fn chrome_height_phys(&self) -> u32 {
        let inner = self.window.inner_size();
        let scale = self.window.scale_factor();
        let desired = ((POPPED_CHROME_HEIGHT_PX as f64) * scale).round().max(48.0) as u32;
        desired.min(inner.height.saturating_sub(64).max(1))
    }

    fn chrome_bounds(&self) -> wry::Rect {
        let inner = self.window.inner_size();
        let ch = self.chrome_height_phys();
        wry::Rect {
            position: tao::dpi::PhysicalPosition::new(0, 0).into(),
            size: tao::dpi::PhysicalSize::new(inner.width.max(1), ch.max(1)).into(),
        }
    }

    fn content_bounds(&self) -> wry::Rect {
        if self.popped {
            let inner = self.window.inner_size();
            let ch = self.chrome_height_phys();
            wry::Rect {
                position: tao::dpi::PhysicalPosition::new(0, ch as i32).into(),
                size: tao::dpi::PhysicalSize::new(
                    inner.width.max(1),
                    inner.height.saturating_sub(ch).max(1),
                )
                .into(),
            }
        } else {
            let w = self.rect[2].max(900) as u32;
            let h = self.rect[3].max(600) as u32;
            let actual_w = if self.rect[2] > 0 {
                self.rect[2] as u32
            } else {
                w
            };
            let actual_h = if self.rect[3] > 0 {
                self.rect[3] as u32
            } else {
                h
            };
            wry::Rect {
                position: tao::dpi::PhysicalPosition::new(0, 0).into(),
                size: tao::dpi::PhysicalSize::new(actual_w.max(1), actual_h.max(1)).into(),
            }
        }
    }

    fn layout_webviews(&self) {
        if let Some(ref chrome) = self.chrome_webview {
            if self.popped {
                let _ = chrome.set_bounds(self.chrome_bounds());
                let _ = chrome.set_visible(true);
            } else {
                let _ = chrome.set_visible(false);
            }
        }
        let cbounds = self.content_bounds();
        for tab in &self.tabs {
            let is_active = tab.id == self.active_tab_id;
            let _ = tab.webview.set_bounds(cbounds);
            let _ = tab.webview.set_visible(is_active);
        }
    }

    fn active_tab(&self) -> Option<&TabEntry> {
        self.tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
    }

    fn active_tab_mut(&mut self) -> Option<&mut TabEntry> {
        let id = self.active_tab_id.clone();
        if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
            return self.tabs.get_mut(idx);
        }
        self.tabs.first_mut()
    }

    fn tab_by_id(&self, id: &str) -> Option<&TabEntry> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn tab_by_id_mut(&mut self, id: &str) -> Option<&mut TabEntry> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn next_tab_id(&mut self) -> String {
        self.next_tab_seq = self.next_tab_seq.saturating_add(1);
        format!("tab-{}", self.next_tab_seq)
    }

    fn update_window_title(&self) {
        let title = if let Some(tab) = self.active_tab() {
            let t = tab_display_title(&tab.title, &tab.url);
            if self.active_profile_id == DEFAULT_PROFILE_ID {
                format!("Gestu Browser — {t}")
            } else {
                format!("Gestu Browser [{}] — {t}", self.active_profile_id)
            }
        } else {
            "Gestu Browser".to_string()
        };
        self.window.set_title(&title);
    }

    fn build_snapshot(&self, profiles: &[BrowserProfileRecord]) -> BrowserStateSnapshot {
        let data_dir = DATA_DIR.get();
        let profile_infos: Vec<BrowserProfileInfo> = profiles
            .iter()
            .map(|p| {
                let count = self.tabs.iter().filter(|t| t.profile_id == p.id).count();
                let has_disk = data_dir
                    .map(|d| profile_user_data_dir(d, &p.id).exists())
                    .unwrap_or(false);
                BrowserProfileInfo {
                    id: p.id.clone(),
                    label: p.label.clone(),
                    is_subagent: p.is_subagent,
                    tab_count: count,
                    active: p.id == self.active_profile_id,
                    has_disk_data: has_disk,
                }
            })
            .collect();
        let tab_infos: Vec<BrowserTabInfo> = self
            .tabs
            .iter()
            .map(|t| BrowserTabInfo {
                id: t.id.clone(),
                profile_id: t.profile_id.clone(),
                title: tab_display_title(&t.title, &t.url),
                url: t.url.clone(),
                active: t.id == self.active_tab_id,
            })
            .collect();
        BrowserStateSnapshot {
            active_profile_id: self.active_profile_id.clone(),
            active_tab_id: self.active_tab_id.clone(),
            popped: self.popped,
            visible: self.visible,
            profiles: profile_infos,
            tabs: tab_infos,
        }
    }

    fn push_chrome_snapshot(&self, snap: &BrowserStateSnapshot) {
        if !self.popped {
            return;
        }
        let Some(ref chrome) = self.chrome_webview else {
            return;
        };
        let (can_back, can_fwd, cur_url) = self
            .active_tab()
            .map(|t| {
                (
                    t.history.can_go_back(),
                    t.history.can_go_forward(),
                    t.url.clone(),
                )
            })
            .unwrap_or((false, false, DEFAULT_START_URL.to_string()));
        let payload = serde_json::json!({
            "active_profile_id": snap.active_profile_id,
            "active_tab_id": snap.active_tab_id,
            "profiles": snap.profiles,
            "tabs": snap.tabs,
            "url": cur_url,
            "can_back": can_back,
            "can_forward": can_fwd,
        });
        if let Ok(js_arg) = serde_json::to_string(&payload) {
            let _ = chrome.evaluate_script(&format!(
                "window.__gestuUpdateChrome&&window.__gestuUpdateChrome({js_arg});"
            ));
        }
    }

    fn sync_shared_state(
        &self,
        profiles: &[BrowserProfileRecord],
        hist_global: &Arc<Mutex<History>>,
        cur_global: &Arc<Mutex<String>>,
        emit_url_changed: bool,
    ) {
        let snap = self.build_snapshot(profiles);
        *lock_recover(browser_state_slot()) = snap.clone();
        if let Some(tab) = self.active_tab() {
            *cur_global.lock().unwrap_or_else(|p| p.into_inner()) = tab.url.clone();
            *hist_global.lock().unwrap_or_else(|p| p.into_inner()) = tab.history.clone();
            if emit_url_changed && let Some(tx) = UI_TX.get() {
                let _ = tx.send(UiNotification::BrowserUrlChanged(tab.url.clone()));
            }
        }
        self.update_window_title();
        self.push_chrome_snapshot(&snap);
        if let Some(tx) = UI_TX.get() {
            let _ = tx.send(UiNotification::BrowserTabsChanged);
        }
    }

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
        let Some(origin) = client_origin(self.owner) else {
            return;
        };
        let state = (self.rect, self.clip, origin);
        if self.applied == Some(state) && self.visible {
            return;
        }
        let [x, y, w, h] = self.rect;
        self.window
            .set_outer_position(tao::dpi::PhysicalPosition::new(origin.0 + x, origin.1 + y));
        self.window.set_inner_size(tao::dpi::PhysicalSize::new(
            w.max(1) as u32,
            h.max(1) as u32,
        ));
        self.layout_webviews();
        let [cx, cy, cw, ch] = self.clip;
        set_region(self.window.hwnd(), cx - x, cy - y, cw, ch);
        if !self.visible {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
            self.unmute_all_tabs();
            unsafe {
                let _ = ShowWindow(HWND(self.window.hwnd() as _), SW_SHOWNOACTIVATE);
            }
            self.visible = true;
        }
        self.applied = Some(state);
    }

    fn pause_and_mute_all_tabs(&self) {
        for tab in &self.tabs {
            set_webview_muted(&tab.webview, true);
            let _ = tab.webview.evaluate_script(
                "try{document.querySelectorAll('audio,video').forEach(function(e){try{e.pause()}catch(_){}})}catch(_){}",
            );
        }
    }

    fn unmute_all_tabs(&self) {
        for tab in &self.tabs {
            set_webview_muted(&tab.webview, false);
        }
    }

    fn hide(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        self.drag_hidden = false;
        self.pause_and_mute_all_tabs();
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
        self.popped = true;
        self.applied = None;
        self.update_window_title();
        self.layout_webviews();
        if !self.visible {
            self.unmute_all_tabs();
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
        self.layout_webviews();
    }

    fn set_pick_mode(&self, on: bool) {
        if let Some(tab) = self.active_tab() {
            let _ = tab.webview.evaluate_script(&format!(
                "window.__gestuSetPickMode&&window.__gestuSetPickMode({})",
                on
            ));
        }
    }
}

fn ensure_web_context<'a>(
    web_contexts: &'a mut HashMap<String, wry::WebContext>,
    profile_id: &str,
) -> Option<&'a mut wry::WebContext> {
    let dir = DATA_DIR.get()?;
    if !web_contexts.contains_key(profile_id) {
        let wv_dir = profile_user_data_dir(dir, profile_id);
        if let Err(err) = std::fs::create_dir_all(&wv_dir) {
            tracing::warn!(
                error = %err,
                profile = %profile_id,
                dir = %wv_dir.display(),
                "failed to create browser profile webview2 data directory"
            );
        }
        web_contexts.insert(profile_id.to_string(), wry::WebContext::new(Some(wv_dir)));
    }
    web_contexts.get_mut(profile_id)
}

fn ensure_profile_record(
    profiles: &mut Vec<BrowserProfileRecord>,
    profile_id: &str,
    label: Option<String>,
) -> bool {
    if profiles.iter().any(|p| p.id == profile_id) {
        return false;
    }
    let is_sub = profile_id.starts_with("sub-");
    let display = label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if profile_id == DEFAULT_PROFILE_ID {
                "Default".to_string()
            } else {
                profile_id.to_string()
            }
        });
    profiles.push(BrowserProfileRecord {
        id: profile_id.to_string(),
        label: display,
        is_subagent: is_sub,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
    });
    if let Some(dir) = DATA_DIR.get() {
        save_persisted_profiles(dir, profiles);
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn build_tab_webview(
    window: &tao::window::Window,
    web_contexts: &mut HashMap<String, wry::WebContext>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    tab_id: String,
    profile_id: String,
    start_url: &str,
    bounds: wry::Rect,
    visible: bool,
) -> Option<TabEntry> {
    let tok = token().to_string();
    let new_win_proxy = proxy.clone();
    let new_win_tab_id = tab_id.clone();
    let load_proxy = proxy.clone();
    let load_tab_id = tab_id.clone();
    let ipc_proxy = proxy.clone();
    let init = init_script()
        .replace("__GESTU_TOKEN__", &tok)
        .replace("__GESTU_TAB_ID__", &tab_id);
    let builder = match ensure_web_context(web_contexts, &profile_id) {
        Some(ctx) => wry::WebViewBuilder::new_with_web_context(ctx),
        None => wry::WebViewBuilder::new(),
    };
    let start = if is_allowed_navigation(start_url) {
        start_url.to_string()
    } else {
        DEFAULT_START_URL.to_string()
    };
    let webview = match builder
        .with_url(start.clone())
        .with_initialization_script(init)
        .with_devtools(true)
        .with_focused(false)
        .with_bounds(bounds)
        .with_visible(visible)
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
            if !is_allowed_navigation(&url) || is_blocked_ad_or_popup_url(&url) || is_popup_window {
                BLOCKED_POPUPS.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    url = %url,
                    is_popup_window,
                    "browser_pane blocked popup/ad new-window request"
                );
                return wry::NewWindowResponse::Deny;
            }
            let _ = new_win_proxy.send_event(HostCmd::OpenTabFromLink {
                source_tab_id: new_win_tab_id.clone(),
                url,
            });
            wry::NewWindowResponse::Deny
        })
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, wry::PageLoadEvent::Finished) {
                let _ = load_proxy.send_event(HostCmd::TabPageLoaded {
                    tab_id: load_tab_id.clone(),
                    url,
                });
            }
        })
        .with_download_started_handler(|_, _| false)
        .with_ipc_handler(move |req| handle_ipc(&ipc_proxy, req.body()))
        .build_as_child(window)
    {
        Ok(wv) => wv,
        Err(err) => {
            tracing::warn!(error = %err, tab_id = %tab_id, profile = %profile_id, "failed to create browser tab WebView2");
            return None;
        }
    };
    let mut history = History::new();
    history.commit(&start);
    Some(TabEntry {
        id: tab_id,
        profile_id,
        webview,
        url: start,
        title: String::new(),
        history,
    })
}

fn build_chrome_webview(
    window: &tao::window::Window,
    chrome_ctx: Option<&mut wry::WebContext>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    bounds: wry::Rect,
    visible: bool,
) -> Option<wry::WebView> {
    let ipc_proxy = proxy.clone();
    let html = popped_chrome_html(token());
    let builder = match chrome_ctx {
        Some(ctx) => wry::WebViewBuilder::new_with_web_context(ctx),
        None => wry::WebViewBuilder::new(),
    };
    match builder
        .with_html(html)
        .with_focused(false)
        .with_bounds(bounds)
        .with_visible(visible)
        .with_navigation_handler(|url| url.starts_with("about:") || url.starts_with("data:"))
        .with_download_started_handler(|_, _| false)
        .with_ipc_handler(move |req| handle_ipc(&ipc_proxy, req.body()))
        .build_as_child(window)
    {
        Ok(wv) => Some(wv),
        Err(err) => {
            tracing::warn!(error = %err, "failed to create popped browser chrome WebView2");
            None
        }
    }
}

fn popped_chrome_html(tok: &str) -> String {
    r#"<!doctype html><html><head><meta charset="utf-8"><style>
*{box-sizing:border-box;margin:0;padding:0;user-select:none}
html,body{width:100%;height:100%;overflow:hidden;background:#14171d;color:#e6e8ee;font:12px/1.2 "Segoe UI",system-ui,sans-serif}
.bar{display:flex;flex-direction:column;width:100%;height:100%;border-bottom:1px solid #2a2f3a}
.row1{display:flex;align-items:center;gap:6px;height:36px;padding:4px 8px;background:#101319;border-bottom:1px solid #222731;overflow:hidden}
.row2{display:flex;align-items:center;gap:6px;height:38px;padding:4px 8px;background:#161a22}
select,button,input{font:12px "Segoe UI",system-ui,sans-serif;color:#e6e8ee;background:#202530;border:1px solid #303746;border-radius:6px;outline:none}
select{height:26px;padding:0 6px;max-width:165px;cursor:pointer}
button{height:26px;padding:0 8px;cursor:pointer;white-space:nowrap;flex-shrink:0}
button:hover{background:#2a3140;border-color:#444e63}
button:disabled{opacity:.4;cursor:default}
button.danger{background:#3a1d22;border-color:#7a333d;color:#ffb4be}
button.danger:hover{background:#52242c}
button.confirm{background:#b91c1c;border-color:#ef4444;color:#fff;font-weight:600}
button.accent{background:#2563eb;border-color:#3b82f6;color:#fff}
.tabs{display:flex;align-items:center;gap:4px;flex:1;min-width:0;overflow-x:auto;scrollbar-width:none}
.tabs::-webkit-scrollbar{display:none}
.tab{display:flex;align-items:center;gap:6px;height:26px;padding:0 8px;max-width:190px;min-width:72px;background:#1a1e27;border:1px solid #282e3b;border-radius:6px;cursor:pointer;flex-shrink:0}
.tab.active{background:#283144;border-color:#4f8ff7;color:#fff}
.tab-title{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:1;font-size:11.5px}
.tab-x{border:none;background:transparent;color:#9aa3b5;height:18px;width:18px;padding:0;border-radius:4px;display:flex;align-items:center;justify-content:center;font-size:13px;line-height:1}
.tab-x:hover{background:#3a4254;color:#fff}
.url{flex:1;height:28px;padding:0 10px;background:#0e1117;border:1px solid #2c3342;border-radius:7px;color:#edf0f6;user-select:text}
.url:focus{border-color:#4f8ff7}
.inline-box{display:none;align-items:center;gap:5px;flex-shrink:0}
.inline-box.show{display:flex}
.inline-box input{height:26px;width:130px;padding:0 7px;background:#0e1117;user-select:text}
.warn-txt{color:#fca5a5;font-size:11.5px;white-space:nowrap}
</style></head><body>
<div class="bar">
  <div class="row1">
    <select id="profSelect" title="Switch isolated browser profile"></select>
    <button id="btnNewProf" title="Create isolated browser profile">+ Profile</button>
    <div id="newProfBox" class="inline-box">
      <input id="newProfInput" placeholder="Profile name..." />
      <button id="btnCreateProf" class="accent">Create</button>
      <button id="btnCancelProf">Cancel</button>
    </div>
    <button id="btnPurgeProf" class="danger" style="display:none" title="Destructive: purge profile cookies and data">Purge</button>
    <div id="purgeConfirmBox" class="inline-box">
      <span id="purgeLabel" class="warn-txt"></span>
      <button id="btnConfirmPurge" class="confirm">Confirm Purge</button>
      <button id="btnCancelPurge">Cancel</button>
    </div>
    <div id="tabs" class="tabs"></div>
    <button id="btnNewTab" title="New tab">+</button>
  </div>
  <div class="row2">
    <button id="btnBack" title="Back">&#8592;</button>
    <button id="btnFwd" title="Forward">&#8594;</button>
    <button id="btnReload" title="Reload">&#8635;</button>
    <input id="urlInput" class="url" placeholder="Enter URL or search..." />
    <button id="btnDock" title="Dock back into Projects">Dock</button>
  </div>
</div>
<script>
(function(){
  var TOK='__GESTU_TOKEN__';
  var state={active_profile_id:'default',active_tab_id:'',profiles:[],tabs:[],url:''};
  function send(cmd){try{window.ipc.postMessage(TOK+'\n'+JSON.stringify({t:'chrome',cmd:cmd}));}catch(_){}}
  var profSelect=document.getElementById('profSelect');
  var btnNewProf=document.getElementById('btnNewProf');
  var newProfBox=document.getElementById('newProfBox');
  var newProfInput=document.getElementById('newProfInput');
  var btnCreateProf=document.getElementById('btnCreateProf');
  var btnCancelProf=document.getElementById('btnCancelProf');
  var btnPurgeProf=document.getElementById('btnPurgeProf');
  var purgeConfirmBox=document.getElementById('purgeConfirmBox');
  var purgeLabel=document.getElementById('purgeLabel');
  var btnConfirmPurge=document.getElementById('btnConfirmPurge');
  var btnCancelPurge=document.getElementById('btnCancelPurge');
  var tabsEl=document.getElementById('tabs');
  var btnNewTab=document.getElementById('btnNewTab');
  var btnBack=document.getElementById('btnBack');
  var btnFwd=document.getElementById('btnFwd');
  var btnReload=document.getElementById('btnReload');
  var urlInput=document.getElementById('urlInput');
  var btnDock=document.getElementById('btnDock');

  profSelect.onchange=function(){purgeConfirmBox.classList.remove('show');send({op:'switch_profile',profile:profSelect.value});};
  btnNewProf.onclick=function(){purgeConfirmBox.classList.remove('show');newProfBox.classList.toggle('show');if(newProfBox.classList.contains('show')){newProfInput.value='';newProfInput.focus();}};
  btnCancelProf.onclick=function(){newProfBox.classList.remove('show');};
  function submitNewProf(){var v=(newProfInput.value||'').trim();if(!v)return;newProfBox.classList.remove('show');send({op:'new_profile',id:v,label:v});}
  btnCreateProf.onclick=submitNewProf;
  newProfInput.onkeydown=function(e){if(e.key==='Enter')submitNewProf();if(e.key==='Escape')newProfBox.classList.remove('show');};

  btnPurgeProf.onclick=function(){
    if(state.active_profile_id==='default')return;
    newProfBox.classList.remove('show');
    purgeLabel.textContent='Purge "'+state.active_profile_id+'" data?';
    purgeConfirmBox.classList.add('show');
  };
  btnCancelPurge.onclick=function(){purgeConfirmBox.classList.remove('show');};
  btnConfirmPurge.onclick=function(){
    var p=state.active_profile_id;
    purgeConfirmBox.classList.remove('show');
    if(p&&p!=='default')send({op:'purge_profile',profile:p});
  };

  btnNewTab.onclick=function(){send({op:'new_tab'});};
  btnBack.onclick=function(){send({op:'back'});};
  btnFwd.onclick=function(){send({op:'forward'});};
  btnReload.onclick=function(){send({op:'reload'});};
  btnDock.onclick=function(){send({op:'dock'});};
  urlInput.onkeydown=function(e){if(e.key==='Enter'){var v=(urlInput.value||'').trim();if(v)send({op:'navigate',url:v});urlInput.blur();}};

  window.__gestuUpdateChrome=function(next){
    state=next||state;
    profSelect.innerHTML='';
    (state.profiles||[]).forEach(function(p){
      var opt=document.createElement('option');
      opt.value=p.id;
      opt.textContent=(p.is_subagent?'[Agent] ':'')+p.label+' ('+p.tab_count+')';
      if(p.id===state.active_profile_id)opt.selected=true;
      profSelect.appendChild(opt);
    });
    var canPurge=state.active_profile_id&&state.active_profile_id!=='default';
    btnPurgeProf.style.display=canPurge?'':'none';
    if(!canPurge)purgeConfirmBox.classList.remove('show');

    tabsEl.innerHTML='';
    (state.tabs||[]).filter(function(t){return t.profile_id===state.active_profile_id;}).forEach(function(t){
      var div=document.createElement('div');
      div.className='tab'+(t.id===state.active_tab_id?' active':'');
      div.title=t.title+' — '+t.url;
      div.onclick=function(){send({op:'switch_tab',tab_id:t.id});};
      var sp=document.createElement('span');
      sp.className='tab-title';
      sp.textContent=t.title||'Tab';
      var x=document.createElement('button');
      x.className='tab-x';
      x.textContent='\u00d7';
      x.title='Close tab';
      x.onclick=function(ev){ev.stopPropagation();send({op:'close_tab',tab_id:t.id});};
      div.appendChild(sp);
      div.appendChild(x);
      tabsEl.appendChild(div);
    });
    if(document.activeElement!==urlInput){urlInput.value=state.url||'';}
    btnBack.disabled=!state.can_back;
    btnFwd.disabled=!state.can_forward;
  };
})();
</script></body></html>"#.replace("__GESTU_TOKEN__", tok)
}

fn spawn_delete_profile_dirs(
    dirs: Vec<(String, PathBuf)>,
    reply_tx: Option<oneshot::Sender<Result<serde_json::Value, String>>>,
) {
    std::thread::Builder::new()
        .name("gestu-browser-profile-purge".into())
        .spawn(move || {
            let mut purged = Vec::new();
            let mut warnings = Vec::new();
            for (pid, path) in dirs {
                let mut deleted = !path.exists();
                if !deleted {
                    for _ in 0..14 {
                        match std::fs::remove_dir_all(&path) {
                            Ok(()) => {
                                deleted = true;
                                break;
                            }
                            Err(_) if !path.exists() => {
                                deleted = true;
                                break;
                            }
                            Err(_) => {
                                std::thread::sleep(Duration::from_millis(220));
                            }
                        }
                    }
                }
                if deleted {
                    purged.push(pid);
                } else {
                    warnings.push(format!(
                        "Profile '{pid}' closed and unregistered, but some files in '{}' were still locked by WebView2; retry purge shortly if needed.",
                        path.display()
                    ));
                }
            }
            if let Some(tx) = UI_TX.get() {
                let _ = tx.send(UiNotification::BrowserTabsChanged);
            }
            if let Some(tx) = reply_tx {
                let _ = tx.send(Ok(serde_json::json!({
                    "success": true,
                    "purged_profiles": purged,
                    "disk_data_deleted": warnings.is_empty(),
                    "warnings": warnings,
                })));
            }
        })
        .ok();
}

fn resolve_target_tab_id(
    live: &mut Live,
    web_contexts: &mut HashMap<String, wry::WebContext>,
    profiles: &mut Vec<BrowserProfileRecord>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    target: &BrowserTarget,
    create_url: Option<&str>,
) -> Option<String> {
    if let Some(ref tid) = target.tab_id
        && let Some(existing) = live.tab_by_id(tid)
    {
        if let Some(ref req_prof) = target.profile
            && !req_prof.eq_ignore_ascii_case("all")
            && !existing.profile_id.eq_ignore_ascii_case(req_prof)
        {
            return None;
        }
        return Some(existing.id.clone());
    }
    if target.tab_id.is_some() {
        return None;
    }

    let prof = target
        .profile
        .as_deref()
        .filter(|p| !p.eq_ignore_ascii_case("all"))
        .map(str::to_string)
        .unwrap_or_else(|| live.active_profile_id.clone());
    ensure_profile_record(profiles, &prof, None);

    if let Some(saved_tid) = live.active_tab_by_profile.get(&prof).cloned()
        && live.tab_by_id(&saved_tid).is_some()
    {
        return Some(saved_tid);
    }
    if let Some(first_in_prof) = live.tabs.iter().find(|t| t.profile_id == prof) {
        let tid = first_in_prof.id.clone();
        live.active_tab_by_profile.insert(prof, tid.clone());
        return Some(tid);
    }

    // Create a fresh tab in `prof` (keep hidden if it belongs to a background/subagent profile).
    let tab_id = live.next_tab_id();
    let is_ui_profile = prof == live.active_profile_id;
    let url = create_url.unwrap_or("about:blank");
    let bounds = live.content_bounds();
    let tab = build_tab_webview(
        &live.window,
        web_contexts,
        proxy,
        tab_id.clone(),
        prof.clone(),
        url,
        bounds,
        is_ui_profile && live.active_tab_id.is_empty(),
    )?;
    live.tabs.push(tab);
    live.active_tab_by_profile.insert(prof, tab_id.clone());
    if is_ui_profile && live.active_tab_id.is_empty() {
        live.active_tab_id = tab_id.clone();
    }
    live.layout_webviews();
    Some(tab_id)
}

fn ensure_live_window<'a>(
    live: &'a mut Option<Live>,
    web_contexts: &mut HashMap<String, wry::WebContext>,
    chrome_web_ctx: &mut Option<wry::WebContext>,
    profiles: &mut Vec<BrowserProfileRecord>,
    target: &tao::event_loop::EventLoopWindowTarget<HostCmd>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    start_url: &str,
    show_popped: bool,
    behind_owner: bool,
) -> Option<&'a mut Live> {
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
            web_contexts,
            chrome_web_ctx.as_mut(),
            profiles,
            target,
            proxy,
            &p,
            start_url,
            should_attach_owner(show_popped),
        ) {
            if show_popped {
                let _ = l.pop_out(behind_owner);
            }
            *live = Some(l);
        }
    }
    live.as_mut()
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

    let mut web_contexts: HashMap<String, wry::WebContext> = HashMap::new();
    let mut chrome_web_ctx: Option<wry::WebContext> = DATA_DIR.get().map(|dir| {
        let chrome_dir = dir.join("browser-chrome");
        let _ = std::fs::create_dir_all(&chrome_dir);
        wry::WebContext::new(Some(chrome_dir))
    });
    let mut profiles: Vec<BrowserProfileRecord> = DATA_DIR
        .get()
        .map(|d| load_persisted_profiles(d))
        .unwrap_or_else(|| vec![default_profile_record()]);

    let mut live: Option<Live> = None;
    let mut desired_url = current_url();
    let mut pick_armed = false;
    let mut pending_pop = false;
    let mut pending_loads: HashMap<String, Vec<oneshot::Sender<String>>> = HashMap::new();
    let hist = history();
    let cur = current_url_slot();

    event_loop.run_return(move |event, target, control_flow| {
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
                            &mut web_contexts,
                            chrome_web_ctx.as_mut(),
                            &mut profiles,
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
                        if let Some(l) = live.as_ref() {
                            l.sync_shared_state(&profiles, &hist, &cur, false);
                        }
                    }
                    if let Some(l) = live.as_mut() {
                        l.owner = p.owner;
                        l.rect = p.rect;
                        l.clip = p.clip;
                        if !l.popped {
                            l.place();
                        }
                    }
                }
                HostCmd::Frame(None) => {
                    let before = live.as_ref().map(|l| l.visible);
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
                        if l.popped {
                            l.dock();
                        }
                        l.hide();
                        l.sync_shared_state(&profiles, &hist, &cur, false);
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
                    if let Some(l) = live.as_mut() {
                        if let Some(tab) = l.active_tab_mut() {
                            tab.url = url.clone();
                            tab.history.commit(&url);
                            let _ = tab.webview.load_url(&url);
                        }
                        l.sync_shared_state(&profiles, &hist, &cur, true);
                    } else {
                        hist.lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .commit(&url);
                    }
                }
                HostCmd::Back => {
                    if let Some(l) = live.as_mut() {
                        if let Some(tab) = l.active_tab_mut() {
                            tab.history.apply_back();
                            let _ = tab.webview.go_back();
                        }
                        l.sync_shared_state(&profiles, &hist, &cur, false);
                    } else {
                        hist.lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .apply_back();
                    }
                }
                HostCmd::Forward => {
                    if let Some(l) = live.as_mut() {
                        if let Some(tab) = l.active_tab_mut() {
                            tab.history.apply_forward();
                            let _ = tab.webview.go_forward();
                        }
                        l.sync_shared_state(&profiles, &hist, &cur, false);
                    } else {
                        hist.lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .apply_forward();
                    }
                }
                HostCmd::Reload => {
                    if let Some(l) = live.as_ref()
                        && let Some(tab) = l.active_tab()
                    {
                        let _ = tab.webview.reload();
                    }
                }
                HostCmd::SetDesignMode(on) => {
                    pick_armed = on;
                    if let Some(l) = live.as_ref() {
                        l.set_pick_mode(on);
                    }
                }
                HostCmd::FocusParent => {
                    if let Some(l) = live.as_ref()
                        && let Some(tab) = l.active_tab()
                    {
                        let _ = tab.webview.focus_parent();
                    }
                }
                HostCmd::TabPageLoaded { tab_id, url } => {
                    let mut is_active = false;
                    if let Some(l) = live.as_mut() {
                        if let Some(tab) = l.tab_by_id_mut(&tab_id) {
                            if is_allowed_navigation(&url) {
                                tab.history.commit(&url);
                            }
                            tab.url = url.clone();
                        }
                        is_active = l.active_tab_id == tab_id;
                        if is_active && pick_armed {
                            l.set_pick_mode(true);
                        }
                        l.sync_shared_state(&profiles, &hist, &cur, is_active);
                    }
                    if let Some(waiters) = pending_loads.remove(&tab_id) {
                        for waiter in waiters {
                            let _ = waiter.send(url.clone());
                        }
                    }
                    if is_active && let Some(waiters) = pending_loads.remove("__active__") {
                        for waiter in waiters {
                            let _ = waiter.send(url.clone());
                        }
                    }
                }
                HostCmd::TabTitleChanged { tab_id, title } => {
                    if let Some(l) = live.as_mut() {
                        let mut changed = false;
                        if let Some(tab) = l.tab_by_id_mut(&tab_id) {
                            let clean = title.trim().to_string();
                            if tab.title != clean {
                                tab.title = clean;
                                changed = true;
                            }
                        }
                        if changed {
                            l.sync_shared_state(&profiles, &hist, &cur, false);
                        }
                    }
                }
                HostCmd::OpenTabFromLink { source_tab_id, url } => {
                    if let Some(l) = live.as_mut() {
                        let (prof, should_activate) = l
                            .tab_by_id(&source_tab_id)
                            .map(|t| (t.profile_id.clone(), t.id == l.active_tab_id))
                            .unwrap_or_else(|| (l.active_profile_id.clone(), true));
                        let new_id = l.next_tab_id();
                        let bounds = l.content_bounds();
                        if let Some(tab) = build_tab_webview(
                            &l.window,
                            &mut web_contexts,
                            &proxy,
                            new_id.clone(),
                            prof.clone(),
                            &url,
                            bounds,
                            should_activate,
                        ) {
                            l.tabs.push(tab);
                            l.active_tab_by_profile.insert(prof, new_id.clone());
                            if should_activate {
                                l.active_tab_id = new_id;
                            }
                            l.layout_webviews();
                            l.sync_shared_state(&profiles, &hist, &cur, should_activate);
                        }
                    }
                }
                HostCmd::UiNewTab { url, profile } => {
                    let start = url.unwrap_or_else(|| DEFAULT_START_URL.to_string());
                    if let Some(l) = ensure_live_window(
                        &mut live,
                        &mut web_contexts,
                        &mut chrome_web_ctx,
                        &mut profiles,
                        target,
                        &proxy,
                        &start,
                        false,
                        false,
                    ) {
                        let prof = profile
                            .and_then(|p| sanitize_profile_id(&p))
                            .unwrap_or_else(|| l.active_profile_id.clone());
                        ensure_profile_record(&mut profiles, &prof, None);
                        let new_id = l.next_tab_id();
                        let bounds = l.content_bounds();
                        if let Some(tab) = build_tab_webview(
                            &l.window,
                            &mut web_contexts,
                            &proxy,
                            new_id.clone(),
                            prof.clone(),
                            &start,
                            bounds,
                            true,
                        ) {
                            l.tabs.push(tab);
                            l.active_profile_id = prof.clone();
                            l.active_tab_id = new_id.clone();
                            l.active_tab_by_profile.insert(prof, new_id);
                            l.layout_webviews();
                            l.sync_shared_state(&profiles, &hist, &cur, true);
                        }
                    }
                }
                HostCmd::UiSwitchTab { tab_id } => {
                    if let Some(l) = live.as_mut()
                        && let Some(prof) = l.tab_by_id(&tab_id).map(|t| t.profile_id.clone())
                    {
                        l.active_profile_id = prof.clone();
                        l.active_tab_id = tab_id.clone();
                        l.active_tab_by_profile.insert(prof, tab_id);
                        l.layout_webviews();
                        if pick_armed {
                            l.set_pick_mode(true);
                        }
                        l.sync_shared_state(&profiles, &hist, &cur, true);
                    }
                }
                HostCmd::UiCloseTab { tab_id } => {
                    if let Some(l) = live.as_mut()
                        && let Some(pos) = l.tabs.iter().position(|t| t.id == tab_id)
                    {
                        let closed = l.tabs.remove(pos);
                        let prof = closed.profile_id.clone();
                        set_webview_muted(&closed.webview, true);
                        let _ = closed.webview.load_url("about:blank");
                        drop(closed);
                        if l.active_tab_by_profile.get(&prof).map(String::as_str)
                            == Some(tab_id.as_str())
                        {
                            l.active_tab_by_profile.remove(&prof);
                        }
                        let next_in_prof = l
                            .tabs
                            .iter()
                            .find(|t| t.profile_id == prof)
                            .map(|t| t.id.clone());
                        if let Some(nid) = next_in_prof {
                            l.active_tab_by_profile.insert(prof.clone(), nid.clone());
                            if l.active_tab_id == tab_id {
                                l.active_tab_id = nid;
                            }
                        } else if l.active_profile_id == prof {
                            // Keep at least one tab open in the active profile.
                            let fresh_id = l.next_tab_id();
                            let bounds = l.content_bounds();
                            if let Some(tab) = build_tab_webview(
                                &l.window,
                                &mut web_contexts,
                                &proxy,
                                fresh_id.clone(),
                                prof.clone(),
                                DEFAULT_START_URL,
                                bounds,
                                true,
                            ) {
                                l.tabs.push(tab);
                                l.active_tab_id = fresh_id.clone();
                                l.active_tab_by_profile.insert(prof, fresh_id);
                            }
                        }
                        l.layout_webviews();
                        l.sync_shared_state(&profiles, &hist, &cur, true);
                    }
                }
                HostCmd::UiCreateProfile {
                    id,
                    label,
                    switch_to,
                } => {
                    if let Some(clean) = sanitize_profile_id(&id) {
                        ensure_profile_record(&mut profiles, &clean, label);
                        if switch_to
                            && let Some(l) = live.as_mut()
                        {
                            l.active_profile_id = clean.clone();
                            let tid = resolve_target_tab_id(
                                l,
                                &mut web_contexts,
                                &mut profiles,
                                &proxy,
                                &BrowserTarget {
                                    profile: Some(clean.clone()),
                                    tab_id: None,
                                },
                                Some(DEFAULT_START_URL),
                            );
                            if let Some(tid) = tid {
                                l.active_tab_id = tid;
                            }
                            l.layout_webviews();
                            l.sync_shared_state(&profiles, &hist, &cur, true);
                        } else if let Some(l) = live.as_ref() {
                            l.sync_shared_state(&profiles, &hist, &cur, false);
                        } else if let Some(tx) = UI_TX.get() {
                            let _ = tx.send(UiNotification::BrowserTabsChanged);
                        }
                    }
                }
                HostCmd::UiSwitchProfile { profile_id } => {
                    if let Some(clean) = sanitize_profile_id(&profile_id) {
                        ensure_profile_record(&mut profiles, &clean, None);
                        if let Some(l) = live.as_mut() {
                            l.active_profile_id = clean.clone();
                            let tid = resolve_target_tab_id(
                                l,
                                &mut web_contexts,
                                &mut profiles,
                                &proxy,
                                &BrowserTarget {
                                    profile: Some(clean.clone()),
                                    tab_id: None,
                                },
                                Some(DEFAULT_START_URL),
                            );
                            if let Some(tid) = tid {
                                l.active_tab_id = tid;
                            }
                            l.layout_webviews();
                            l.sync_shared_state(&profiles, &hist, &cur, true);
                        } else {
                            lock_recover(browser_state_slot()).active_profile_id = clean;
                            if let Some(tx) = UI_TX.get() {
                                let _ = tx.send(UiNotification::BrowserTabsChanged);
                            }
                        }
                    }
                }
                HostCmd::UiPurgeProfile { profile_id } => {
                    if let Some(clean) = sanitize_profile_id(&profile_id)
                        && clean != DEFAULT_PROFILE_ID
                    {
                        let targets = vec![clean];
                        purge_profiles_on_host(
                            &mut live,
                            &mut web_contexts,
                            &mut profiles,
                            &proxy,
                            &hist,
                            &cur,
                            targets,
                            None,
                        );
                    }
                }
                HostCmd::UiPurgeSubagentProfiles => {
                    let targets: Vec<String> = profiles
                        .iter()
                        .filter(|p| p.id != DEFAULT_PROFILE_ID && (p.is_subagent || p.id.starts_with("sub-")))
                        .map(|p| p.id.clone())
                        .collect();
                    purge_profiles_on_host(
                        &mut live,
                        &mut web_contexts,
                        &mut profiles,
                        &proxy,
                        &hist,
                        &cur,
                        targets,
                        None,
                    );
                }
                HostCmd::ChromeAction(cc) => match cc {
                    ChromeCmd::NewTab(url) => {
                        let _ = proxy.send_event(HostCmd::UiNewTab { url, profile: None });
                    }
                    ChromeCmd::SwitchTab(tid) => {
                        let _ = proxy.send_event(HostCmd::UiSwitchTab { tab_id: tid });
                    }
                    ChromeCmd::CloseTab(tid) => {
                        let _ = proxy.send_event(HostCmd::UiCloseTab { tab_id: tid });
                    }
                    ChromeCmd::Navigate(raw) => {
                        if let Some(u) = normalize_address(&raw) {
                            let _ = proxy.send_event(HostCmd::Navigate(u));
                        }
                    }
                    ChromeCmd::Back => {
                        let _ = proxy.send_event(HostCmd::Back);
                    }
                    ChromeCmd::Forward => {
                        let _ = proxy.send_event(HostCmd::Forward);
                    }
                    ChromeCmd::Reload => {
                        let _ = proxy.send_event(HostCmd::Reload);
                    }
                    ChromeCmd::SwitchProfile(p) => {
                        let _ = proxy.send_event(HostCmd::UiSwitchProfile { profile_id: p });
                    }
                    ChromeCmd::NewProfile { id, label } => {
                        let _ = proxy.send_event(HostCmd::UiCreateProfile {
                            id,
                            label,
                            switch_to: true,
                        });
                    }
                    ChromeCmd::PurgeProfile(p) => {
                        let _ = proxy.send_event(HostCmd::UiPurgeProfile { profile_id: p });
                    }
                    ChromeCmd::Dock => {
                        let _ = proxy.send_event(HostCmd::Dock);
                    }
                },
                HostCmd::PopOut => match live.as_mut() {
                    Some(l) => {
                        if next_popped(l.popped, PopCmd::PopOut) == l.popped {
                            tracing::info!("browser pop-out ignored: already popped");
                        } else {
                            let (pos, size) = l.pop_out(false);
                            l.sync_shared_state(&profiles, &hist, &cur, false);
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
                                l.sync_shared_state(&profiles, &hist, &cur, false);
                                tracing::info!("browser docked");
                            }
                        }
                        None => {
                            tracing::info!("browser dock ignored: no live pane");
                        }
                    }
                }
                HostCmd::AgentEnsureOpen {
                    target: br_target,
                    url,
                    load_tx,
                    behind_owner,
                } => {
                    let is_background_profile = br_target
                        .profile
                        .as_deref()
                        .is_some_and(|p| p != DEFAULT_PROFILE_ID);
                    let initial_url = url.clone().unwrap_or_else(|| desired_url.clone());
                    let was_none = live.is_none();
                    if let Some(l) = ensure_live_window(
                        &mut live,
                        &mut web_contexts,
                        &mut chrome_web_ctx,
                        &mut profiles,
                        target,
                        &proxy,
                        &desired_url,
                        !is_background_profile,
                        behind_owner,
                    ) {
                        if !is_background_profile && !l.visible {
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
                        if let Some(tid) = resolve_target_tab_id(
                            l,
                            &mut web_contexts,
                            &mut profiles,
                            &proxy,
                            &br_target,
                            Some(&initial_url),
                        ) {
                            let is_active_tab = l.active_tab_id == tid;
                            if let Some(tx) = load_tx {
                                pending_loads.entry(tid.clone()).or_default().push(tx);
                            }
                            if let Some(u) = url.as_ref() {
                                if is_active_tab {
                                    desired_url = u.clone();
                                }
                                if let Some(tab) = l.tab_by_id_mut(&tid) {
                                    let cur_now = tab.url.clone();
                                    let cur_base = cur_now.split('#').next().unwrap_or(&cur_now);
                                    let target_base = u.split('#').next().unwrap_or(u);
                                    let just_created_with_url = was_none && cur_now == *u;
                                    tab.url = u.clone();
                                    tab.history.commit(u);
                                    if just_created_with_url {
                                        // Initial load already kicked off when tab was created.
                                    } else if cur_now == *u && !u.contains('#') {
                                        let _ = tab.webview.reload();
                                    } else if u.contains('#') && cur_base == target_base {
                                        let _ = tab.webview.load_url(u);
                                        if let Some(tx) = pending_loads
                                            .get_mut(&tid)
                                            .and_then(|v| v.pop())
                                        {
                                            let _ = tx.send(u.clone());
                                        }
                                    } else {
                                        let _ = tab.webview.load_url(u);
                                    }
                                }
                            } else if let Some(tx) = pending_loads
                                .get_mut(&tid)
                                .and_then(|v| v.pop())
                            {
                                let u_now = l
                                    .tab_by_id(&tid)
                                    .map(|t| t.url.clone())
                                    .unwrap_or_else(current_url);
                                let _ = tx.send(u_now);
                            }
                            l.sync_shared_state(&profiles, &hist, &cur, is_active_tab);
                        } else if let Some(tx) = load_tx {
                            let _ = tx.send(initial_url);
                        }
                    } else if let Some(tx) = load_tx {
                        let _ = tx.send(initial_url);
                    }
                }
                HostCmd::AgentHistory {
                    target: br_target,
                    action,
                    load_tx,
                } => {
                    if let Some(l) = live.as_mut()
                        && let Some(tid) = resolve_target_tab_id(
                            l,
                            &mut web_contexts,
                            &mut profiles,
                            &proxy,
                            &br_target,
                            None,
                        )
                    {
                        pending_loads.entry(tid.clone()).or_default().push(load_tx);
                        if let Some(tab) = l.tab_by_id_mut(&tid) {
                            match action.as_str() {
                                "back" => {
                                    tab.history.apply_back();
                                    let _ = tab.webview.go_back();
                                }
                                "forward" => {
                                    tab.history.apply_forward();
                                    let _ = tab.webview.go_forward();
                                }
                                _ => {
                                    let _ = tab.webview.reload();
                                }
                            }
                        }
                        l.sync_shared_state(&profiles, &hist, &cur, false);
                    } else {
                        let _ = load_tx.send(current_url());
                    }
                }
                HostCmd::RegisterLoadWaiter {
                    target: br_target,
                    tx,
                } => {
                    let key = if let Some(l) = live.as_mut() {
                        resolve_target_tab_id(
                            l,
                            &mut web_contexts,
                            &mut profiles,
                            &proxy,
                            &br_target,
                            None,
                        )
                        .unwrap_or_else(|| "__active__".to_string())
                    } else {
                        "__active__".to_string()
                    };
                    pending_loads.entry(key).or_default().push(tx);
                }
                HostCmd::EvalRpc {
                    target: br_target,
                    req_id,
                    script,
                } => {
                    let is_bg = br_target
                        .profile
                        .as_deref()
                        .is_some_and(|p| p != DEFAULT_PROFILE_ID);
                    if let Some(l) = ensure_live_window(
                        &mut live,
                        &mut web_contexts,
                        &mut chrome_web_ctx,
                        &mut profiles,
                        target,
                        &proxy,
                        &desired_url,
                        !is_bg,
                        true,
                    ) && let Some(tid) = resolve_target_tab_id(
                        l,
                        &mut web_contexts,
                        &mut profiles,
                        &proxy,
                        &br_target,
                        None,
                    ) && let Some(tab) = l.tab_by_id(&tid)
                    {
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
                        if let Err(err) = tab.webview.evaluate_script(&wrapped)
                            && let Some(tx) = lock_recover(pending_rpc()).remove(&req_id)
                        {
                            let _ = tx.send(Err(format!("WebView2 evaluate_script failed: {err}")));
                        }
                    } else if let Some(tx) = lock_recover(pending_rpc()).remove(&req_id) {
                        let _ = tx.send(Err("Built-in WebView2 browser tab could not be resolved.".into()));
                    }
                }
                HostCmd::CaptureScreenshot {
                    target: br_target,
                    out_dir,
                    reply_tx,
                } => {
                    if let Some(l) = live.as_mut() {
                        use tao::platform::windows::WindowExtWindows;
                        let tid = resolve_target_tab_id(
                            l,
                            &mut web_contexts,
                            &mut profiles,
                            &proxy,
                            &br_target,
                            None,
                        );
                        let (url, prof_id, tab_id_str) = tid
                            .as_deref()
                            .and_then(|id| l.tab_by_id(id))
                            .map(|t| (t.url.clone(), t.profile_id.clone(), t.id.clone()))
                            .unwrap_or_else(|| {
                                (current_url(), l.active_profile_id.clone(), l.active_tab_id.clone())
                            });
                        let hwnd = l.window.hwnd();
                        let res = capture_hwnd_jpeg(hwnd, &out_dir).map(|(path, w, h)| {
                            serde_json::json!({
                                "success": true,
                                "path": path.display().to_string(),
                                "_inline_image_path": path.display().to_string(),
                                "width": w,
                                "height": h,
                                "url": url,
                                "profile_id": prof_id,
                                "tab_id": tab_id_str,
                            })
                        });
                        let _ = reply_tx.send(res);
                    } else {
                        let _ = reply_tx.send(Err("Built-in browser is not open yet; call browser_navigate first.".into()));
                    }
                }
                HostCmd::CdpCall {
                    target: br_target,
                    method,
                    params_json,
                    reply_tx,
                } => {
                    if let Some(l) = live.as_mut()
                        && let Some(tid) = resolve_target_tab_id(
                            l,
                            &mut web_contexts,
                            &mut profiles,
                            &proxy,
                            &br_target,
                            None,
                        )
                        && let Some(tab) = l.tab_by_id(&tid)
                    {
                        use wry::WebViewExtWindows as _;
                        let reply_slot = Arc::new(Mutex::new(Some(reply_tx)));
                        let ctrl = tab.webview.controller();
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
                HostCmd::AgentManageTabs {
                    target: br_target,
                    action,
                    url,
                    tab_id,
                    index,
                    reply_tx,
                } => {
                    let res = handle_agent_manage_tabs(
                        &mut live,
                        &mut web_contexts,
                        &mut chrome_web_ctx,
                        &mut profiles,
                        target,
                        &proxy,
                        &hist,
                        &cur,
                        &br_target,
                        &action,
                        url,
                        tab_id,
                        index,
                        &desired_url,
                    );
                    let _ = reply_tx.send(res);
                }
                HostCmd::AgentManageProfiles {
                    action,
                    profile,
                    label,
                    reply_tx,
                } => {
                    handle_agent_manage_profiles(
                        &mut live,
                        &mut web_contexts,
                        &mut profiles,
                        &proxy,
                        &hist,
                        &cur,
                        &action,
                        profile,
                        label,
                        reply_tx,
                    );
                }
                HostCmd::CleanupProfile {
                    profile,
                    delete_data,
                    reply_tx,
                } => {
                    if let Some(clean) = sanitize_profile_id(&profile)
                        && clean != DEFAULT_PROFILE_ID
                    {
                        if delete_data {
                            purge_profiles_on_host(
                                &mut live,
                                &mut web_contexts,
                                &mut profiles,
                                &proxy,
                                &hist,
                                &cur,
                                vec![clean],
                                Some(reply_tx),
                            );
                        } else {
                            // Non-destructive cleanup (e.g. `subagent_kill`): close live tabs and
                            // drop the profile's WebContext, but preserve disk data until explicitly purged.
                            let mut closed_tabs = 0usize;
                            if let Some(l) = live.as_mut() {
                                let before = l.tabs.len();
                                l.tabs.retain(|t| t.profile_id != clean);
                                closed_tabs = before.saturating_sub(l.tabs.len());
                                l.active_tab_by_profile.remove(&clean);
                                if l.active_profile_id == clean {
                                    l.active_profile_id = DEFAULT_PROFILE_ID.to_string();
                                    let tid = resolve_target_tab_id(
                                        l,
                                        &mut web_contexts,
                                        &mut profiles,
                                        &proxy,
                                        &BrowserTarget {
                                            profile: Some(DEFAULT_PROFILE_ID.to_string()),
                                            tab_id: None,
                                        },
                                        Some(DEFAULT_START_URL),
                                    );
                                    if let Some(tid) = tid {
                                        l.active_tab_id = tid;
                                    }
                                }
                                l.layout_webviews();
                                l.sync_shared_state(&profiles, &hist, &cur, false);
                            }
                            web_contexts.remove(&clean);
                            let _ = reply_tx.send(Ok(serde_json::json!({
                                "success": true,
                                "profile": clean,
                                "closed_tabs": closed_tabs,
                                "disk_data_deleted": false,
                            })));
                        }
                    } else {
                        let _ = reply_tx.send(Err("Cannot clean up the 'default' or invalid profile.".into()));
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
                    l.pause_and_mute_all_tabs();
                    hide_window(l.window.hwnd());
                    l.visible = false;
                    l.dock();
                    l.sync_shared_state(&profiles, &hist, &cur, false);
                    if let Some(tx) = UI_TX.get() {
                        let _ = tx.send(UiNotification::BrowserClosed);
                    }
                    tracing::info!("browser popped window CloseRequested -> paused, muted, and hidden cleanly");
                }
            }
            Event::WindowEvent {
                event: tao::event::WindowEvent::Resized(_size),
                window_id,
                ..
            } => {
                if let Some(l) = live
                    .as_mut()
                    .filter(|l| l.popped && l.window.id() == window_id)
                {
                    l.layout_webviews();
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

#[allow(clippy::too_many_arguments)]
fn purge_profiles_on_host(
    live: &mut Option<Live>,
    web_contexts: &mut HashMap<String, wry::WebContext>,
    profiles: &mut Vec<BrowserProfileRecord>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    hist: &Arc<Mutex<History>>,
    cur: &Arc<Mutex<String>>,
    target_ids: Vec<String>,
    reply_tx: Option<oneshot::Sender<Result<serde_json::Value, String>>>,
) {
    let clean_ids: Vec<String> = target_ids
        .into_iter()
        .filter_map(|p| sanitize_profile_id(&p))
        .filter(|p| p != DEFAULT_PROFILE_ID)
        .collect();
    if clean_ids.is_empty() {
        if let Some(tx) = reply_tx {
            let _ = tx.send(Ok(serde_json::json!({
                "success": true,
                "purged_profiles": [],
                "disk_data_deleted": true,
                "note": "No matching non-default browser profiles to purge."
            })));
        }
        return;
    }

    // 1. Drop all WebViews belonging to the purged profiles first so WebView2 can unlock files.
    if let Some(l) = live.as_mut() {
        l.tabs.retain(|t| !clean_ids.contains(&t.profile_id));
        for pid in &clean_ids {
            l.active_tab_by_profile.remove(pid);
        }
        if clean_ids.contains(&l.active_profile_id) {
            l.active_profile_id = DEFAULT_PROFILE_ID.to_string();
        }
    }
    // 2. Drop WebContexts for purged profiles.
    for pid in &clean_ids {
        web_contexts.remove(pid);
    }
    // 3. Remove from profile manifest & persist.
    profiles.retain(|p| !clean_ids.contains(&p.id));
    if let Some(dir) = DATA_DIR.get() {
        save_persisted_profiles(dir, profiles);
    }
    // 4. Ensure active profile has a visible tab and sync UI immediately.
    if let Some(l) = live.as_mut() {
        let active_missing = l.tab_by_id(&l.active_tab_id).is_none();
        if active_missing {
            let prof = l.active_profile_id.clone();
            if let Some(tid) = resolve_target_tab_id(
                l,
                web_contexts,
                profiles,
                proxy,
                &BrowserTarget {
                    profile: Some(prof),
                    tab_id: None,
                },
                Some(DEFAULT_START_URL),
            ) {
                l.active_tab_id = tid;
            }
        }
        l.layout_webviews();
        l.sync_shared_state(profiles, hist, cur, true);
    } else {
        let mut snap = lock_recover(browser_state_slot());
        if clean_ids.contains(&snap.active_profile_id) {
            snap.active_profile_id = DEFAULT_PROFILE_ID.to_string();
        }
        snap.profiles.retain(|p| !clean_ids.contains(&p.id));
        drop(snap);
        if let Some(tx) = UI_TX.get() {
            let _ = tx.send(UiNotification::BrowserTabsChanged);
        }
    }

    // 5. Delete profile data directories on disk with retry (WebView2 releases handles async).
    let dirs_to_delete: Vec<(String, PathBuf)> = if let Some(dir) = DATA_DIR.get() {
        clean_ids
            .iter()
            .map(|pid| (pid.clone(), profile_user_data_dir(dir, pid)))
            .collect()
    } else {
        Vec::new()
    };
    spawn_delete_profile_dirs(dirs_to_delete, reply_tx);
}

#[allow(clippy::too_many_arguments)]
fn handle_agent_manage_tabs(
    live: &mut Option<Live>,
    web_contexts: &mut HashMap<String, wry::WebContext>,
    chrome_web_ctx: &mut Option<wry::WebContext>,
    profiles: &mut Vec<BrowserProfileRecord>,
    target: &tao::event_loop::EventLoopWindowTarget<HostCmd>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    hist: &Arc<Mutex<History>>,
    cur: &Arc<Mutex<String>>,
    br_target: &BrowserTarget,
    action: &str,
    url: Option<String>,
    tab_id: Option<String>,
    index: Option<usize>,
    desired_url: &str,
) -> Result<serde_json::Value, String> {
    let list_all = br_target
        .profile
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("all"));
    let target_profile = br_target
        .profile
        .as_deref()
        .filter(|p| !p.eq_ignore_ascii_case("all"))
        .map(str::to_string);

    if action == "list" {
        let snap = if let Some(l) = live.as_ref() {
            l.build_snapshot(profiles)
        } else {
            snapshot_state()
        };
        let scope_profile = target_profile
            .clone()
            .unwrap_or_else(|| snap.active_profile_id.clone());
        let tabs_json: Vec<serde_json::Value> = snap
            .tabs
            .iter()
            .filter(|t| list_all || t.profile_id == scope_profile)
            .enumerate()
            .map(|(i, t)| {
                serde_json::json!({
                    "index": i + 1,
                    "id": t.id,
                    "profile": t.profile_id,
                    "title": t.title,
                    "url": t.url,
                    "active": t.active,
                })
            })
            .collect();
        return Ok(serde_json::json!({
            "success": true,
            "browser_engine": "webview2",
            "action": "list",
            "active_profile": snap.active_profile_id,
            "profile": if list_all { "all" } else { scope_profile.as_str() },
            "tab_count": tabs_json.len(),
            "tabs": tabs_json,
            "profiles": snap.profiles,
        }));
    }

    let is_bg = target_profile
        .as_deref()
        .is_some_and(|p| p != DEFAULT_PROFILE_ID);
    let Some(l) = ensure_live_window(
        live,
        web_contexts,
        chrome_web_ctx,
        profiles,
        target,
        proxy,
        desired_url,
        !is_bg,
        true,
    ) else {
        return Err("Built-in WebView2 browser could not be started.".into());
    };

    let prof = target_profile.unwrap_or_else(|| l.active_profile_id.clone());
    ensure_profile_record(profiles, &prof, None);

    match action {
        "new" => {
            let start = url
                .as_deref()
                .and_then(normalize_address)
                .unwrap_or_else(|| DEFAULT_START_URL.to_string());
            let new_id = l.next_tab_id();
            let activate_ui = prof == l.active_profile_id;
            let bounds = l.content_bounds();
            let Some(tab) = build_tab_webview(
                &l.window,
                web_contexts,
                proxy,
                new_id.clone(),
                prof.clone(),
                &start,
                bounds,
                activate_ui,
            ) else {
                return Err("Failed to create new WebView2 tab.".into());
            };
            l.tabs.push(tab);
            l.active_tab_by_profile.insert(prof.clone(), new_id.clone());
            if activate_ui {
                l.active_tab_id = new_id.clone();
            }
            l.layout_webviews();
            l.sync_shared_state(profiles, hist, cur, activate_ui);
            let prof_count = l.tabs.iter().filter(|t| t.profile_id == prof).count();
            Ok(serde_json::json!({
                "success": true,
                "browser_engine": "webview2",
                "action": "new",
                "tab_id": new_id,
                "profile": prof,
                "url": start,
                "tab_count": prof_count,
            }))
        }
        "switch" => {
            let prof_tabs: Vec<String> = l
                .tabs
                .iter()
                .filter(|t| list_all || t.profile_id == prof)
                .map(|t| t.id.clone())
                .collect();
            let chosen = tab_id
                .or_else(|| br_target.tab_id.clone())
                .or_else(|| {
                    index
                        .and_then(|i| i.checked_sub(1))
                        .and_then(|i| prof_tabs.get(i).cloned())
                })
                .ok_or_else(|| "Provide 'tab_id' or 1-based 'index' to switch tabs.".to_string())?;
            let Some(chosen_prof) = l.tab_by_id(&chosen).map(|t| t.profile_id.clone()) else {
                return Err(format!("Tab '{chosen}' not found."));
            };
            if !list_all && chosen_prof != prof {
                return Err(format!(
                    "Tab '{chosen}' belongs to profile '{chosen_prof}', not '{prof}'."
                ));
            }
            l.active_tab_by_profile
                .insert(chosen_prof.clone(), chosen.clone());
            let activate_ui = chosen_prof == l.active_profile_id || br_target.profile.is_none();
            if activate_ui {
                l.active_profile_id = chosen_prof.clone();
                l.active_tab_id = chosen.clone();
            }
            l.layout_webviews();
            l.sync_shared_state(profiles, hist, cur, activate_ui);
            let (u, title) = l
                .tab_by_id(&chosen)
                .map(|t| (t.url.clone(), tab_display_title(&t.title, &t.url)))
                .unwrap_or_default();
            Ok(serde_json::json!({
                "success": true,
                "browser_engine": "webview2",
                "action": "switch",
                "tab_id": chosen,
                "profile": chosen_prof,
                "url": u,
                "title": title,
            }))
        }
        "close" => {
            let prof_tabs: Vec<String> = l
                .tabs
                .iter()
                .filter(|t| list_all || t.profile_id == prof)
                .map(|t| t.id.clone())
                .collect();
            let chosen = tab_id
                .or_else(|| br_target.tab_id.clone())
                .or_else(|| {
                    index
                        .and_then(|i| i.checked_sub(1))
                        .and_then(|i| prof_tabs.get(i).cloned())
                })
                .or_else(|| l.active_tab_by_profile.get(&prof).cloned())
                .ok_or_else(|| "No matching tab to close.".to_string())?;
            let Some(pos) = l.tabs.iter().position(|t| t.id == chosen) else {
                return Err(format!("Tab '{chosen}' not found."));
            };
            if !list_all && l.tabs[pos].profile_id != prof {
                return Err(format!("Tab '{chosen}' belongs to another profile."));
            }
            let closed = l.tabs.remove(pos);
            let closed_prof = closed.profile_id.clone();
            drop(closed);
            if l.active_tab_by_profile
                .get(&closed_prof)
                .map(String::as_str)
                == Some(chosen.as_str())
            {
                l.active_tab_by_profile.remove(&closed_prof);
            }
            if let Some(next_id) = l
                .tabs
                .iter()
                .find(|t| t.profile_id == closed_prof)
                .map(|t| t.id.clone())
            {
                l.active_tab_by_profile
                    .insert(closed_prof.clone(), next_id.clone());
                if l.active_tab_id == chosen {
                    l.active_tab_id = next_id;
                }
            } else if l.active_profile_id == closed_prof {
                let fresh_id = l.next_tab_id();
                let bounds = l.content_bounds();
                if let Some(tab) = build_tab_webview(
                    &l.window,
                    web_contexts,
                    proxy,
                    fresh_id.clone(),
                    closed_prof.clone(),
                    DEFAULT_START_URL,
                    bounds,
                    true,
                ) {
                    l.tabs.push(tab);
                    l.active_tab_id = fresh_id.clone();
                    l.active_tab_by_profile
                        .insert(closed_prof.clone(), fresh_id);
                }
            }
            l.layout_webviews();
            l.sync_shared_state(profiles, hist, cur, true);
            let remaining = l
                .tabs
                .iter()
                .filter(|t| t.profile_id == closed_prof)
                .count();
            Ok(serde_json::json!({
                "success": true,
                "browser_engine": "webview2",
                "action": "close",
                "closed_tab_id": chosen,
                "profile": closed_prof,
                "remaining_tabs": remaining,
            }))
        }
        other => Err(format!("Unsupported browser_tabs action '{other}'.")),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_agent_manage_profiles(
    live: &mut Option<Live>,
    web_contexts: &mut HashMap<String, wry::WebContext>,
    profiles: &mut Vec<BrowserProfileRecord>,
    proxy: &tao::event_loop::EventLoopProxy<HostCmd>,
    hist: &Arc<Mutex<History>>,
    cur: &Arc<Mutex<String>>,
    action: &str,
    profile: Option<String>,
    label: Option<String>,
    reply_tx: oneshot::Sender<Result<serde_json::Value, String>>,
) {
    match action {
        "list" => {
            let snap = if let Some(l) = live.as_ref() {
                l.build_snapshot(profiles)
            } else {
                snapshot_state()
            };
            let _ = reply_tx.send(Ok(serde_json::json!({
                "success": true,
                "action": "list_profiles",
                "active_profile": snap.active_profile_id,
                "profiles": snap.profiles,
            })));
        }
        "new" => {
            let Some(raw) = profile.as_deref() else {
                let _ = reply_tx.send(Err("'profile' is required for new_profile.".into()));
                return;
            };
            let Some(clean) = sanitize_profile_id(raw) else {
                let _ = reply_tx.send(Err(format!("Invalid profile id '{raw}'.")));
                return;
            };
            let created = ensure_profile_record(profiles, &clean, label);
            if let Some(l) = live.as_ref() {
                l.sync_shared_state(profiles, hist, cur, false);
            } else if let Some(tx) = UI_TX.get() {
                let _ = tx.send(UiNotification::BrowserTabsChanged);
            }
            let _ = reply_tx.send(Ok(serde_json::json!({
                "success": true,
                "action": "new_profile",
                "profile": clean,
                "created": created,
            })));
        }
        "switch" => {
            let Some(raw) = profile.as_deref() else {
                let _ = reply_tx.send(Err("'profile' is required for switch_profile.".into()));
                return;
            };
            let Some(clean) = sanitize_profile_id(raw) else {
                let _ = reply_tx.send(Err(format!("Invalid profile id '{raw}'.")));
                return;
            };
            ensure_profile_record(profiles, &clean, label);
            if let Some(l) = live.as_mut() {
                l.active_profile_id = clean.clone();
                if let Some(tid) = resolve_target_tab_id(
                    l,
                    web_contexts,
                    profiles,
                    proxy,
                    &BrowserTarget {
                        profile: Some(clean.clone()),
                        tab_id: None,
                    },
                    Some(DEFAULT_START_URL),
                ) {
                    l.active_tab_id = tid;
                }
                l.layout_webviews();
                l.sync_shared_state(profiles, hist, cur, true);
            } else {
                lock_recover(browser_state_slot()).active_profile_id = clean.clone();
                if let Some(tx) = UI_TX.get() {
                    let _ = tx.send(UiNotification::BrowserTabsChanged);
                }
            }
            let _ = reply_tx.send(Ok(serde_json::json!({
                "success": true,
                "action": "switch_profile",
                "active_profile": clean,
            })));
        }
        "purge" => {
            let Some(raw) = profile.as_deref() else {
                let _ = reply_tx.send(Err("'profile' is required for purge_profile.".into()));
                return;
            };
            let Some(clean) = sanitize_profile_id(raw) else {
                let _ = reply_tx.send(Err(format!("Invalid profile id '{raw}'.")));
                return;
            };
            if clean == DEFAULT_PROFILE_ID {
                let _ = reply_tx.send(Err("Cannot purge the 'default' browser profile.".into()));
                return;
            }
            purge_profiles_on_host(
                live,
                web_contexts,
                profiles,
                proxy,
                hist,
                cur,
                vec![clean],
                Some(reply_tx),
            );
        }
        "purge_subagents" => {
            let targets: Vec<String> = profiles
                .iter()
                .filter(|p| {
                    p.id != DEFAULT_PROFILE_ID && (p.is_subagent || p.id.starts_with("sub-"))
                })
                .map(|p| p.id.clone())
                .collect();
            purge_profiles_on_host(
                live,
                web_contexts,
                profiles,
                proxy,
                hist,
                cur,
                targets,
                Some(reply_tx),
            );
        }
        other => {
            let _ = reply_tx.send(Err(format!("Unsupported profile action '{other}'.")));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_pane(
    web_contexts: &mut HashMap<String, wry::WebContext>,
    chrome_web_ctx: Option<&mut wry::WebContext>,
    profiles: &mut Vec<BrowserProfileRecord>,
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

    ensure_profile_record(profiles, DEFAULT_PROFILE_ID, Some("Default".into()));

    let chrome_bounds = wry::Rect {
        position: tao::dpi::PhysicalPosition::new(0, 0).into(),
        size: tao::dpi::PhysicalSize::new(p.rect[2].max(1) as u32, POPPED_CHROME_HEIGHT_PX).into(),
    };
    let chrome_webview = build_chrome_webview(&window, chrome_web_ctx, proxy, chrome_bounds, false);

    let initial_bounds = wry::Rect {
        position: tao::dpi::PhysicalPosition::new(0, 0).into(),
        size: tao::dpi::PhysicalSize::new(p.rect[2].max(1) as u32, p.rect[3].max(1) as u32).into(),
    };
    let first_tab_id = "tab-1".to_string();
    let first_tab = build_tab_webview(
        &window,
        web_contexts,
        proxy,
        first_tab_id.clone(),
        DEFAULT_PROFILE_ID.to_string(),
        start_url,
        initial_bounds,
        true,
    )?;
    let mut active_tab_by_profile = HashMap::new();
    active_tab_by_profile.insert(DEFAULT_PROFILE_ID.to_string(), first_tab_id.clone());

    Some(Live {
        window,
        chrome_webview,
        tabs: vec![first_tab],
        active_profile_id: DEFAULT_PROFILE_ID.to_string(),
        active_tab_id: first_tab_id,
        active_tab_by_profile,
        next_tab_seq: 1,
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
    let Some((tok, json)) = body.split_once('\n') else {
        return;
    };
    if tok != token() {
        return;
    }
    let Ok(msg) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    match msg.get("t").and_then(|t| t.as_str()) {
        Some("esc") => {
            let _ = proxy.send_event(HostCmd::FocusParent);
        }
        Some("title") => {
            if let Some(tab_id) = msg.get("tab").and_then(|v| v.as_str())
                && let Some(title) = msg.get("v").and_then(|v| v.as_str())
            {
                let _ = proxy.send_event(HostCmd::TabTitleChanged {
                    tab_id: tab_id.to_string(),
                    title: title.to_string(),
                });
            }
        }
        Some("chrome") => {
            if let Some(cmd) = msg.get("cmd")
                && let Some(op) = cmd.get("op").and_then(|v| v.as_str())
            {
                let parsed = match op {
                    "new_tab" => Some(ChromeCmd::NewTab(
                        cmd.get("url").and_then(|v| v.as_str()).map(str::to_string),
                    )),
                    "switch_tab" => cmd
                        .get("tab_id")
                        .and_then(|v| v.as_str())
                        .map(|s| ChromeCmd::SwitchTab(s.to_string())),
                    "close_tab" => cmd
                        .get("tab_id")
                        .and_then(|v| v.as_str())
                        .map(|s| ChromeCmd::CloseTab(s.to_string())),
                    "navigate" => cmd
                        .get("url")
                        .and_then(|v| v.as_str())
                        .map(|s| ChromeCmd::Navigate(s.to_string())),
                    "back" => Some(ChromeCmd::Back),
                    "forward" => Some(ChromeCmd::Forward),
                    "reload" => Some(ChromeCmd::Reload),
                    "switch_profile" => cmd
                        .get("profile")
                        .and_then(|v| v.as_str())
                        .map(|s| ChromeCmd::SwitchProfile(s.to_string())),
                    "new_profile" => {
                        cmd.get("id")
                            .and_then(|v| v.as_str())
                            .map(|s| ChromeCmd::NewProfile {
                                id: s.to_string(),
                                label: cmd
                                    .get("label")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                            })
                    }
                    "purge_profile" => cmd
                        .get("profile")
                        .and_then(|v| v.as_str())
                        .map(|s| ChromeCmd::PurgeProfile(s.to_string())),
                    "dock" => Some(ChromeCmd::Dock),
                    _ => None,
                };
                if let Some(c) = parsed {
                    let _ = proxy.send_event(HostCmd::ChromeAction(c));
                }
            }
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
var TAB_ID='__GESTU_TAB_ID__';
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
function __postTitle(){try{post({t:'title',tab:TAB_ID,v:String(document.title||'').slice(0,120)});}catch(_){}}
if(document.readyState==='loading'){document.addEventListener('DOMContentLoaded',__postTitle,{once:true});}else{__postTitle();}
window.addEventListener('load',__postTitle);
try{
  var __lastTitle=document.title||'';
  setInterval(function(){var t=document.title||'';if(t!==__lastTitle){__lastTitle=t;__postTitle();}},900);
}catch(_){}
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

fn pin_tab(mut target: BrowserTarget) -> Result<BrowserTarget, String> {
    if target.tab_id.is_some() {
        return Ok(target);
    }
    let mut info = serde_json::json!({});
    annotate_snapshot_with_tab_context(&mut info, &target);
    target.tab_id = info["tab_id"].as_str().map(str::to_owned);
    target.profile = info["profile_id"].as_str().map(str::to_owned);
    if target.tab_id.is_none() {
        return Err("No active tab. Navigate or open a tab first.".into());
    }
    Ok(target)
}

async fn browser_view(target: &BrowserTarget) -> Result<crate::vision::View, String> {
    let state = eval_rpc_async(target, crate::vision::VIEW.into(), 3).await?;
    crate::vision::View::new(
        format!("webview2:{:?}:{:?}", target.profile, target.tab_id),
        state,
    )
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
    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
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
                let key_str =
                    if (modifiers & 2) != 0 || (modifiers & 1) != 0 || (modifiers & 4) != 0 {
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
    target: &BrowserTarget,
    method: &str,
    params: serde_json::Value,
    timeout_secs: u64,
) -> Result<serde_json::Value, String> {
    let (tx, rx) = oneshot::channel();
    let Some(proxy) = host_proxy() else {
        return Err("Built-in browser host thread is unavailable.".into());
    };
    if !matches!(params["type"].as_str(), Some("mouseReleased" | "keyUp")) {
        gestu_tools::control::check()?;
    }
    let params_json = params.to_string();
    if proxy
        .send_event(HostCmd::CdpCall {
            target: target.clone(),
            method: method.to_string(),
            params_json,
            reply_tx: tx,
        })
        .is_err()
    {
        return Err(format!(
            "Failed to dispatch CDP {method} to built-in browser."
        ));
    }
    let raw = match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(res)) => res?,
        Ok(Err(_)) => return Err(format!("Browser CDP {method} reply channel closed.")),
        Err(_) => {
            return Err(format!(
                "Browser CDP {method} timed out after {timeout_secs}s."
            ));
        }
    };
    if raw.trim().is_empty() {
        Ok(serde_json::json!({}))
    } else {
        serde_json::from_str::<serde_json::Value>(&raw)
            .map_err(|e| format!("Invalid JSON from WebView2 CDP {method}: {e}"))
    }
}

async fn dispatch_cdp_key_spec(target: &BrowserTarget, spec: &CdpKeySpec) -> Result<(), String> {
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
    cdp_call_async(target, "Input.dispatchKeyEvent", down, 5).await?;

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
    cdp_call_async(target, "Input.dispatchKeyEvent", up, 5).await?;
    Ok(())
}

async fn eval_rpc_async(
    target: &BrowserTarget,
    script: String,
    timeout_secs: u64,
) -> Result<serde_json::Value, String> {
    gestu_tools::control::check()?;
    let req_id = uuid::Uuid::new_v4().simple().to_string();
    let (tx, rx) = oneshot::channel();
    lock_recover(pending_rpc()).insert(req_id.clone(), tx);
    let Some(proxy) = host_proxy() else {
        lock_recover(pending_rpc()).remove(&req_id);
        return Err("Built-in browser host thread is unavailable.".into());
    };
    if proxy
        .send_event(HostCmd::EvalRpc {
            target: target.clone(),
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
            Err(format!(
                "Built-in browser script timed out after {timeout_secs}s."
            ))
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

pub(crate) fn click_script(
    index: Option<usize>,
    selector: Option<&str>,
    text: Option<&str>,
) -> String {
    element_script(index, selector, text, false)
}

pub(crate) fn hover_params(point: &serde_json::Value) -> Result<serde_json::Value, String> {
    if point["success"] != true || !point["x"].is_number() || !point["y"].is_number() {
        return Err(point["error"]
            .as_str()
            .unwrap_or("Missing hover target")
            .to_owned());
    }
    Ok(
        serde_json::json!({"type":"mouseMoved","x":point["x"],"y":point["y"],"buttons":0,"pointerType":"mouse"}),
    )
}

pub(crate) fn element_script(
    index: Option<usize>,
    selector: Option<&str>,
    text: Option<&str>,
    hover: bool,
) -> String {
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
  if (__DIRECT_LABEL__) {
    // Match an exact label first, then a unique whole word/phrase, never a partial ID.
    var eligible = vis.filter(c => !c.disabled && c.getAttribute('aria-disabled') !== 'true');
    function matchLabel(eligible, needle) {
      if (!needle) return [];
      var exact = eligible.filter(c => __labelOf(c).trim().toLowerCase() === needle);
      return exact.length ? exact : eligible.filter(function(c) {
        var label = __labelOf(c).trim().toLowerCase();
        var word = ch => !!ch && /[\p{L}\p{N}]/u.test(ch);
        for (var i = label.indexOf(needle); i >= 0; i = label.indexOf(needle, i + 1)) {
          if (!word(label[i-1]) && !word(label[i+needle.length])) return true;
        }
        return false;
      });
    }
    var hits = matchLabel(eligible, needle);
    if (!hits.length && needle.endsWith(' button')) {
      var buttons = eligible.filter(c => c.matches('button,input[type=submit],input[type=button],[role=button]'));
      hits = matchLabel(buttons, needle.slice(0,-7).trim());
    }
    if (hits.length !== 1) return {success:false,error:'No unique visible label. Inspect browser_snapshot before acting.'};
    el = hits[0];
  } else {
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
if (!__HOVER__ && typeof el.focus === 'function') el.focus();
var bounds=el.getBoundingClientRect();
var hit=document.elementFromPoint(bounds.left+bounds.width/2,bounds.top+bounds.height/2);
if(!el.isConnected || el.disabled || el.getAttribute('aria-disabled')==='true' || !hit || !(hit===el||el.contains(hit))) {
  return {success:false,error:'Target obscured, disabled or gone. Refresh the snapshot.'};
}
if (__HOVER__) {
  return {success:true, x:bounds.left+bounds.width/2, y:bounds.top+bounds.height/2};
}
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
    .replace("__DIRECT_LABEL__", if gestu_tools::browser::direct_label_click() { "true" } else { "false" })
    .replace("__HOVER__", if hover { "true" } else { "false" })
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
if (el.type==='password' || el.autocomplete==='one-time-code') {
  return {success:false, protected_field:true, error:'Authentication needs manual entry.'};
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

pub(crate) fn scroll_script(
    direction: &str,
    amount: i32,
    index: Option<usize>,
    selector: Option<&str>,
) -> String {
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

fn annotate_snapshot_with_tab_context(val: &mut serde_json::Value, target: &BrowserTarget) {
    let snap = snapshot_state();
    let prof_id = target
        .profile
        .clone()
        .filter(|p| !p.eq_ignore_ascii_case("all"))
        .unwrap_or_else(|| snap.active_profile_id.clone());
    let tab_id = target
        .tab_id
        .clone()
        .or_else(|| {
            snap.tabs
                .iter()
                .find(|t| t.profile_id == prof_id && t.active)
                .or_else(|| snap.tabs.iter().find(|t| t.profile_id == prof_id))
                .map(|t| t.id.clone())
        })
        .unwrap_or_else(|| snap.active_tab_id.clone());
    let tab_count = snap.tabs.iter().filter(|t| t.profile_id == prof_id).count();
    if let Some(obj) = val.as_object_mut() {
        obj.insert("profile_id".into(), serde_json::json!(prof_id));
        if !tab_id.is_empty() {
            obj.insert("tab_id".into(), serde_json::json!(tab_id));
        }
        obj.insert("tab_count".into(), serde_json::json!(tab_count));
    }
}

async fn snapshot_with_retry(
    target: &BrowserTarget,
    max_text: usize,
    max_elems: usize,
    filter: Option<&str>,
    include_selectors: bool,
) -> Result<serde_json::Value, String> {
    let script = snapshot_script(max_text, max_elems, filter, include_selectors);
    let mut res = match eval_rpc_async(target, script.clone(), 10).await {
        Ok(v) => v,
        Err(_) => {
            // A page navigation may have destroyed the JS execution context mid-call; wait briefly
            // and retry once on the settled document.
            tokio::time::sleep(Duration::from_millis(650)).await;
            eval_rpc_async(target, script, 10).await?
        }
    };
    annotate_snapshot_with_tab_context(&mut res, target);
    Ok(res)
}

async fn wait_for_settle_after_action(
    target: &BrowserTarget,
    load_rx: Option<oneshot::Receiver<String>>,
    likely_navigating: bool,
    _settle_ms: u64,
) {
    if likely_navigating && let Some(rx) = load_rx {
        let _ = tokio::time::timeout(Duration::from_secs(4), rx).await;
    }
    let _ = eval_rpc_async(target, crate::vision::SETTLE.into(), 2).await;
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

fn capture_hwnd_jpeg(
    hwnd_raw: isize,
    out_dir: &std::path::Path,
) -> Result<(PathBuf, u32, u32), String> {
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
        if w > 1920 || h > 1920 {
            dyn_img = dyn_img.resize(1920, 1920, image::imageops::FilterType::CatmullRom);
        }
        let rgb_out = dyn_img.into_rgb8();
        let final_w = rgb_out.width();
        let final_h = rgb_out.height();
        let filename = format!("browser_{}.jpg", chrono::Utc::now().timestamp_millis());
        let out_path = out_dir.join(filename);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 86)
            .encode_image(&rgb_out)
            .map_err(|e| format!("Failed to encode browser screenshot: {e}"))?;
        std::fs::write(&out_path, jpeg)
            .map_err(|e| format!("Failed to save browser screenshot: {e}"))?;
        Ok((out_path, final_w, final_h))
    }
}

/// Live desktop implementation of [`gestu_tools::browser::BrowserDriver`] that routes seamlessly
/// between Gestu's built-in multi-tab / multi-profile WebView2 browser and Google Chrome Debug
/// Mode (CDP) based on Settings.
pub struct DesktopBrowserDriver {
    settings: gestu_storage::settings::AppSettings,
    data_dir: PathBuf,
    target: BrowserTarget,
}

impl DesktopBrowserDriver {
    pub fn new(settings: gestu_storage::settings::AppSettings, data_dir: PathBuf) -> Self {
        Self {
            settings,
            data_dir,
            target: BrowserTarget::default(),
        }
    }

    fn use_chrome_cdp(&self) -> bool {
        // Isolated named / subagent browser profiles always run in Gestu's multi-profile WebView2
        // so subagents never collide with the user's live external Chrome session.
        self.settings.browser_engine() == "chrome_cdp" && self.target.profile.is_none()
    }
}

impl gestu_tools::browser::BrowserDriver for DesktopBrowserDriver {
    fn prepare_input(&self) -> gestu_tools::browser::BrowserFuture {
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let dir = self.data_dir.clone();
            return Box::pin(
                async move { crate::chrome_cdp::prepare_input(&settings, &dir).await },
            );
        }
        let target = self.target.clone();
        Box::pin(async move {
            browser_view(&pin_tab(target)?).await?.bind()?;
            Ok(serde_json::json!({}))
        })
    }

    fn scoped(
        &self,
        target: BrowserTarget,
    ) -> Option<Arc<dyn gestu_tools::browser::BrowserDriver>> {
        let merged = BrowserTarget {
            profile: target.profile.or_else(|| self.target.profile.clone()),
            tab_id: target.tab_id.or_else(|| self.target.tab_id.clone()),
        };
        Some(Arc::new(Self {
            settings: self.settings.clone(),
            data_dir: self.data_dir.clone(),
            target: merged,
        }))
    }

    fn navigate(&self, url: &str, wait_ms: u64) -> gestu_tools::browser::BrowserFuture {
        let raw = url.to_string();
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::navigate(&settings, &data_dir, &raw, wait_ms).await
            });
        }
        let target = self.target.clone();
        Box::pin(async move {
            let Some(normalized) = normalize_address(&raw) else {
                return Err(format!(
                    "Blocked or invalid URL '{raw}' (only http/https/localhost/about:blank allowed)."
                ));
            };
            let is_bg_profile = target
                .profile
                .as_deref()
                .is_some_and(|p| p != DEFAULT_PROFILE_ID);
            if !is_bg_profile {
                AGENT_ACTIVE.store(true, Ordering::SeqCst);
                SUPPRESSED.store(false, Ordering::SeqCst);
                REPORT_BLOCK_LOGGED.store(false, Ordering::SeqCst);
            }

            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread could not be started.".into());
            };
            proxy
                .send_event(HostCmd::AgentEnsureOpen {
                    target: target.clone(),
                    url: Some(normalized.clone()),
                    load_tx: Some(tx),
                    behind_owner: true,
                })
                .map_err(|_| "Failed to send navigate command to built-in browser.".to_string())?;

            let _loaded_url = tokio::time::timeout(Duration::from_secs(7), rx).await;
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            snapshot_with_retry(&target, 2_200, 35, None, false).await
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
        let target = self.target.clone();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread is unavailable.".into());
            };
            proxy
                .send_event(HostCmd::AgentHistory {
                    target: target.clone(),
                    action: act,
                    load_tx: tx,
                })
                .map_err(|_| "Failed to send history command to built-in browser.".to_string())?;
            let _ = tokio::time::timeout(Duration::from_secs(7), rx).await;
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            snapshot_with_retry(&target, 2_200, 35, None, false).await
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
        let target = self.target.clone();
        Box::pin(async move {
            snapshot_with_retry(
                &target,
                max_text_chars,
                max_elements,
                filter.as_deref(),
                include_selectors,
            )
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
        let target = self.target.clone();
        Box::pin(async move {
            let target = pin_tab(target)?;
            browser_view(&target).await?.claim_action("click")?;
            // Register TabPageLoaded waiter BEFORE firing the click so full link/form navigations
            // are awaited cleanly instead of snapshotting the stale outgoing document.
            let load_rx = if let Some(proxy) = host_proxy() {
                let (tx, rx) = oneshot::channel();
                let _ = proxy.send_event(HostCmd::RegisterLoadWaiter {
                    target: target.clone(),
                    tx,
                });
                Some(rx)
            } else {
                None
            };

            let click_out = eval_rpc_async(
                &target,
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
                    if !navigating && gestu_tools::browser::direct_label_click() {
                        return Ok(click_res);
                    }
                    wait_for_settle_after_action(&target, load_rx, navigating, 350).await;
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
                    match snapshot_with_retry(&target, 2_200, 35, None, false).await {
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
                    wait_for_settle_after_action(&target, load_rx, true, 0).await;
                    let mut out = snapshot_with_retry(&target, 2_200, 35, None, false)
                        .await
                        .unwrap_or_else(|_| serde_json::json!({}));
                    out["success"] = serde_json::json!(false);
                    out["error"] =
                        serde_json::json!("Click outcome unknown. Inspect before repeating.");
                    Ok(out)
                }
            }
        })
    }

    fn hover(
        &self,
        index: Option<usize>,
        selector: Option<String>,
        text: Option<String>,
    ) -> gestu_tools::browser::BrowserFuture {
        let script = element_script(index, selector.as_deref(), text.as_deref(), true);
        if self.use_chrome_cdp() {
            let settings = self.settings.clone();
            let data_dir = self.data_dir.clone();
            return Box::pin(async move {
                crate::chrome_cdp::hover(&settings, &data_dir, &script).await
            });
        }
        let target = self.target.clone();
        Box::pin(async move {
            let target = pin_tab(target)?;
            browser_view(&target).await?.claim_action("hover")?;
            let point = eval_rpc_async(&target, script, 10).await?;
            let params = hover_params(&point)?;
            gestu_tools::control::check()?;
            cdp_call_async(&target, "Input.dispatchMouseEvent", params, 5).await?;
            Ok(serde_json::json!({"success":true,"hovered":true}))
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
        let target = self.target.clone();
        Box::pin(async move {
            let target = pin_tab(target)?;
            let view = browser_view(&target).await?;
            let (mut css_x, mut css_y, drag_end) = view.coords(&action)?;
            if let Some((lock, params)) = view.motion(&action, css_x, css_y)? {
                let image = cdp_call_async(&target, "Page.captureScreenshot", params, 3).await?;
                let state = eval_rpc_async(&target, crate::vision::VIEW.into(), 2).await?;
                (css_x, css_y) = view.locate(&lock, &image, &state)?;
            }

            let load_rx = if !action.hover_only {
                host_proxy().map(|proxy| {
                    let (tx, rx) = oneshot::channel();
                    let _ = proxy.send_event(HostCmd::RegisterLoadWaiter {
                        target: target.clone(),
                        tx,
                    });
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
                &target,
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
                    &target,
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
                    if let Err(e) = gestu_tools::control::check() {
                        let _=cdp_call_async(&target,"Input.dispatchMouseEvent",serde_json::json!({"type":"mouseReleased","x":css_x,"y":css_y,"button":button,"buttons":0,"clickCount":1}),2).await;
                        return Err(e);
                    }
                    let t = (step as f64) / (DRAG_STEPS as f64);
                    let mx = css_x + (end_css_x - css_x) * t;
                    let my = css_y + (end_css_y - css_y) * t;
                    cdp_call_async(
                        &target,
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
                    &target,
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
                        &target,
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
                        &target,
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
                wait_for_settle_after_action(&target, load_rx, false, 240).await;
            } else {
                wait_for_settle_after_action(&target, None, false, 0).await;
            }

            let probe = eval_rpc_async(
                &target,
                format!(
                    "var el = document.elementFromPoint({css_x}, {css_y}); \
                     var sel = window.getSelection ? String(window.getSelection() || '').trim().slice(0, 1200) : ''; \
                     return {{ tag: el ? el.tagName.toLowerCase() : null, selected_text: sel }};"
                ),
                4,
            )
            .await
            .ok();

            let mut snap = snapshot_with_retry(&target, 2_200, 35, None, false)
                .await
                .unwrap_or_else(|_| serde_json::json!({ "success": true, "url": current_url() }));
            if let Some(obj) = snap.as_object_mut() {
                obj.insert("delivery".into(), serde_json::json!("dispatched"));
                obj.insert("verification".into(), serde_json::json!("unknown"));
                obj.insert(
                    "input_method".into(),
                    serde_json::Value::String("cdp".into()),
                );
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
                    obj.insert(
                        "selected_text".into(),
                        serde_json::Value::String(sel.to_string()),
                    );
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
        let target = self.target.clone();
        Box::pin(async move {
            let target = pin_tab(target)?;
            browser_view(&target).await?.claim_action("type_text")?;
            if press_key
                .as_deref()
                .is_some_and(|s| parse_cdp_key_spec(s).is_none())
            {
                return Err("Unsupported shortcut".into());
            }
            let will_submit = submit || press_key.as_deref() == Some("Enter");
            let load_rx = if will_submit {
                host_proxy().map(|proxy| {
                    let (tx, rx) = oneshot::channel();
                    let _ = proxy.send_event(HostCmd::RegisterLoadWaiter {
                        target: target.clone(),
                        tx,
                    });
                    rx
                })
            } else {
                None
            };

            let has_explicit_dom_target = index.is_some() || selector.is_some() || label.is_some();
            let wants_cdp_key = press_key.as_deref().is_some_and(|k| {
                k.contains('+')
                    || !matches!(k, "Enter" | "Escape" | "Tab" | "ArrowDown" | "ArrowUp")
            });

            if !has_explicit_dom_target && wants_cdp_key {
                // Direct in-browser keyboard shortcut / canvas hotkey via WebView2 CDP — zero OS focus steal.
                if let Some(ref t) = text
                    && !t.is_empty()
                {
                    cdp_call_async(
                        &target,
                        "Input.insertText",
                        serde_json::json!({ "text": t }),
                        5,
                    )
                    .await?;
                }
                if let Some(ref k) = press_key
                    && let Some(spec) = parse_cdp_key_spec(k)
                {
                    dispatch_cdp_key_spec(&target, &spec).await?;
                }
                if submit
                    && press_key.as_deref() != Some("Enter")
                    && let Some(spec) = parse_cdp_key_spec("Enter")
                {
                    dispatch_cdp_key_spec(&target, &spec).await?;
                }
                wait_for_settle_after_action(&target, load_rx, will_submit, 240).await;
                let mut snap = snapshot_with_retry(&target, 1_800, 30, None, false)
                    .await
                    .unwrap_or_else(
                        |_| serde_json::json!({ "success": true, "url": current_url() }),
                    );
                if let Some(obj) = snap.as_object_mut() {
                    obj.insert("typed_ok".into(), serde_json::Value::Bool(true));
                    obj.insert(
                        "input_method".into(),
                        serde_json::Value::String("cdp".into()),
                    );
                }
                return Ok(snap);
            }

            let type_out = eval_rpc_async(
                &target,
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
                        if !has_explicit_dom_target && res["protected_field"] != true {
                            if let Some(ref t) = text
                                && !t.is_empty()
                            {
                                cdp_call_async(
                                    &target,
                                    "Input.insertText",
                                    serde_json::json!({ "text": t }),
                                    5,
                                )
                                .await?;
                            }
                            if let Some(ref k) = press_key
                                && let Some(spec) = parse_cdp_key_spec(k)
                            {
                                dispatch_cdp_key_spec(&target, &spec).await?;
                            }
                            if submit
                                && press_key.as_deref() != Some("Enter")
                                && let Some(spec) = parse_cdp_key_spec("Enter")
                            {
                                dispatch_cdp_key_spec(&target, &spec).await?;
                            }
                            wait_for_settle_after_action(&target, load_rx, will_submit, 240).await;
                            let mut snap = snapshot_with_retry(&target, 1_800, 30, None, false)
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
                        dispatch_cdp_key_spec(&target, &spec).await?;
                    }
                    if will_submit {
                        wait_for_settle_after_action(&target, load_rx, true, 400).await;
                        if let Ok(mut snap) =
                            snapshot_with_retry(&target, 2_200, 35, None, false).await
                        {
                            if let Some(obj) = snap.as_object_mut() {
                                obj.insert("typed_ok".into(), serde_json::Value::Bool(true));
                            }
                            return Ok(snap);
                        }
                    } else {
                        wait_for_settle_after_action(&target, None, false, 0).await;
                        if let Ok(mut snap) =
                            snapshot_with_retry(&target, 1_200, 30, None, false).await
                        {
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
                    wait_for_settle_after_action(&target, load_rx, true, 400).await;
                    let mut out = snapshot_with_retry(&target, 2_200, 35, None, false)
                        .await
                        .unwrap_or_else(|_| serde_json::json!({}));
                    out["success"] = serde_json::json!(false);
                    out["error"] =
                        serde_json::json!("Submission outcome unknown. Inspect before repeating.");
                    Ok(out)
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
        let target = self.target.clone();
        Box::pin(async move {
            let target = pin_tab(target)?;
            browser_view(&target).await?.claim_action("scroll")?;
            let _ = eval_rpc_async(
                &target,
                scroll_script(&direction, amount, index, selector.as_deref()),
                10,
            )
            .await?;
            wait_for_settle_after_action(&target, None, false, 0).await;
            let mut snap = snapshot_with_retry(&target, 2_000, 35, None, false).await?;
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
        let target = self.target.clone();
        Box::pin(async move { eval_rpc_async(&target, eval_user_script(&expression), 15).await })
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
        let target = self.target.clone();
        Box::pin(async move {
            let target = pin_tab(target)?;
            let view = browser_view(&target).await?;
            let plan = view.plan(region.as_ref(), (overview_max_dim, overview_quality))?;
            if let Some(mut out) = view.crop(&plan, grid_overlay, &out_dir, "webview2")? {
                annotate_snapshot_with_tab_context(&mut out, &target);
                return Ok(out);
            }
            let watch_target = target.clone();
            let params = plan.params.clone();
            let hot = view.watch(&plan.params, move || {
                let (target, params) = (watch_target.clone(), params.clone());
                async move {
                    let state = eval_rpc_async(&target, crate::vision::VIEW.into(), 2).await?;
                    if state["private"] == true || state["visible"] != true {
                        return Err("Tab paused".into());
                    }
                    let shot = cdp_call_async(&target, "Page.captureScreenshot", params, 2).await?;
                    Ok((state, shot))
                }
            });
            let data = match hot {
                Some(data) => Ok(data),
                None => {
                    cdp_call_async(&target, "Page.captureScreenshot", plan.params.clone(), 8).await
                }
            };
            let current = eval_rpc_async(&target, crate::vision::VIEW.into(), 3).await?;
            if !view.same(&current) {
                return Err("Document changed during capture".into());
            }
            if let Ok(data) = data {
                let mut out = view.finish(plan, grid_overlay, &out_dir, "webview2", data)?;
                annotate_snapshot_with_tab_context(&mut out, &target);
                return Ok(out);
            }
            if region.is_some() || grid_overlay || gestu_llm::control::TURN.try_with(|_| ()).is_ok()
            {
                return Err("WebView2 capture unavailable. Refresh the view.".into());
            }
            // File fallback is limited to diagnostic calls and is never a live input reference.
            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread is unavailable.".into());
            };
            proxy
                .send_event(HostCmd::CaptureScreenshot {
                    target: target.clone(),
                    out_dir,
                    reply_tx: tx,
                })
                .map_err(|_| "Failed to request browser screenshot.".to_string())?;
            let mut val = match tokio::time::timeout(Duration::from_secs(10), rx).await {
                Ok(Ok(res)) => res?,
                Ok(Err(_)) => return Err("Browser screenshot reply channel closed.".into()),
                Err(_) => return Err("Timed out waiting for browser screenshot.".into()),
            };
            annotate_snapshot_with_tab_context(&mut val, &target);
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
        let target = self.target.clone();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread is unavailable.".into());
            };
            proxy
                .send_event(HostCmd::AgentManageTabs {
                    target,
                    action: act,
                    url,
                    tab_id,
                    index,
                    reply_tx: tx,
                })
                .map_err(|_| "Failed to send tab command to built-in browser.".to_string())?;
            match tokio::time::timeout(Duration::from_secs(10), rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err("Browser tab reply channel closed.".into()),
                Err(_) => Err("Timed out waiting for built-in browser tab operation.".into()),
            }
        })
    }

    fn manage_profiles(
        &self,
        action: &str,
        profile: Option<String>,
        label: Option<String>,
    ) -> gestu_tools::browser::BrowserFuture {
        let act = action.to_string();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Err("Built-in browser host thread is unavailable.".into());
            };
            proxy
                .send_event(HostCmd::AgentManageProfiles {
                    action: act,
                    profile,
                    label,
                    reply_tx: tx,
                })
                .map_err(|_| "Failed to send profile command to built-in browser.".to_string())?;
            match tokio::time::timeout(Duration::from_secs(12), rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err("Browser profile reply channel closed.".into()),
                Err(_) => Err("Timed out waiting for built-in browser profile operation.".into()),
            }
        })
    }

    fn cleanup_profile(
        &self,
        profile: &str,
        delete_data: bool,
    ) -> gestu_tools::browser::BrowserFuture {
        let prof = profile.to_string();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            let Some(proxy) = host_proxy() else {
                return Ok(
                    serde_json::json!({ "success": true, "note": "Browser host not running." }),
                );
            };
            proxy
                .send_event(HostCmd::CleanupProfile {
                    profile: prof,
                    delete_data,
                    reply_tx: tx,
                })
                .map_err(|_| {
                    "Failed to send cleanup_profile command to built-in browser.".to_string()
                })?;
            match tokio::time::timeout(Duration::from_secs(10), rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err("Browser cleanup reply channel closed.".into()),
                Err(_) => Err("Timed out waiting for browser profile cleanup.".into()),
            }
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
        assert_eq!(
            normalize_address("about:blank").as_deref(),
            Some("about:blank")
        );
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
        assert_eq!(pop_geometry((0, 0), (-5, -5)), ((48, 48), (640, 480)));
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
        assert!(is_blocked_ad_or_popup_url(
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js"
        ));
        assert!(is_blocked_ad_or_popup_url(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"
        ));
        assert!(is_blocked_ad_or_popup_url("https://popads.net/pop.js"));
        assert!(is_blocked_ad_or_popup_url(
            "https://www.hltv.org/out2/EksbCB4oDS~token"
        ));
        assert!(is_blocked_ad_or_popup_url(
            "https://example.com/clickout/offer-1"
        ));
        assert!(is_blocked_ad_or_popup_url(
            "https://www.google.com/aclk?sa=L&ai=123"
        ));

        // Legitimate sites & localhost dev servers must never be blocked.
        assert!(!is_blocked_ad_or_popup_url(
            "https://www.hltv.org/matches/2400796/natus-vincere-vs-furia"
        ));
        assert!(!is_blocked_ad_or_popup_url(
            "https://github.com/openai/codex"
        ));
        assert!(!is_blocked_ad_or_popup_url(
            "https://duckduckgo.com/?q=rust"
        ));
        assert!(!is_blocked_ad_or_popup_url(
            "http://localhost:3000/out/preview"
        ));
        assert!(!is_blocked_ad_or_popup_url(
            "http://127.0.0.1:8080/out2/local"
        ));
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
        let frame = gestu_tools::control::Frame::new(
            "tab".into(),
            "doc".into(),
            [0., 0., 1000., 562.5],
            [1280, 720],
        );
        assert_eq!(frame.map(640., 360.).unwrap(), (500., 281.25));
        assert!(frame.map(5000., 5000.).is_err());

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

    #[test]
    fn browser_profile_paths_persistence_and_model_state_formatting() {
        let tmp =
            std::env::temp_dir().join(format!("gestu-prof-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();

        assert_eq!(
            profile_user_data_dir(&tmp, "default"),
            tmp.join("browser-webview2")
        );
        assert_eq!(
            profile_user_data_dir(&tmp, "work"),
            tmp.join("browser-profiles").join("work")
        );
        assert_eq!(
            sanitize_profile_id("  My Work!  ").as_deref(),
            Some("my-work")
        );
        assert_eq!(sanitize_profile_id(".."), None);

        // Save and reload profiles + auto-discover unindexed subagent directory.
        let recs = vec![
            default_profile_record(),
            BrowserProfileRecord {
                id: "work".into(),
                label: "Work".into(),
                is_subagent: false,
                created_at_ms: 100,
            },
        ];
        save_persisted_profiles(&tmp, &recs);
        std::fs::create_dir_all(tmp.join("browser-profiles").join("sub-deadbeef")).unwrap();
        let loaded = load_persisted_profiles(&tmp);
        assert_eq!(loaded[0].id, "default");
        assert!(loaded.iter().any(|p| p.id == "work" && !p.is_subagent));
        assert!(
            loaded
                .iter()
                .any(|p| p.id == "sub-deadbeef" && p.is_subagent)
        );

        // Empty unused browser produces None (zero prompt overhead).
        assert!(format_browser_state_for_snapshot(&BrowserStateSnapshot::default()).is_none());

        // Active multi-tab / multi-profile snapshot formats concisely for the model.
        let snap = BrowserStateSnapshot {
            active_profile_id: "default".into(),
            active_tab_id: "tab-2".into(),
            popped: false,
            visible: true,
            profiles: vec![
                BrowserProfileInfo {
                    id: "default".into(),
                    label: "Default".into(),
                    is_subagent: false,
                    tab_count: 2,
                    active: true,
                    has_disk_data: true,
                },
                BrowserProfileInfo {
                    id: "sub-11223344".into(),
                    label: "sub-11223344".into(),
                    is_subagent: true,
                    tab_count: 1,
                    active: false,
                    has_disk_data: true,
                },
            ],
            tabs: vec![
                BrowserTabInfo {
                    id: "tab-1".into(),
                    profile_id: "default".into(),
                    title: "DuckDuckGo".into(),
                    url: "https://duckduckgo.com".into(),
                    active: false,
                },
                BrowserTabInfo {
                    id: "tab-2".into(),
                    profile_id: "default".into(),
                    title: "GitHub".into(),
                    url: "https://github.com".into(),
                    active: true,
                },
                BrowserTabInfo {
                    id: "tab-3".into(),
                    profile_id: "sub-11223344".into(),
                    title: "Rust Docs".into(),
                    url: "https://doc.rust-lang.org".into(),
                    active: false,
                },
            ],
        };
        let formatted = format_browser_state_for_snapshot(&snap).expect("formatted state");
        assert!(formatted.contains("[Built-in Browser State]"));
        assert!(formatted.contains("[tab-2] (active)"));
        assert!(formatted.contains("profile=sub-11223344"));
        assert!(formatted.contains("Purging profiles requires explicit user approval"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
