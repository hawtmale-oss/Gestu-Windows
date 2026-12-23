//! Control sessions live for one agent turn. Frames never enter persistent chat history.
use crate::engine::SteeringQueue;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU8, AtomicU64, Ordering},
};
use tokio::sync::watch;

static GENERATION: AtomicU64 = AtomicU64::new(1);
pub static CONTROL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub fn interrupt() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}
pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

#[derive(Clone)]
pub struct Session {
    once: Option<Arc<std::sync::atomic::AtomicBool>>,
    consecutive_no_change: Arc<AtomicU8>,
    pub id: String,
    pub generation: u64,
    pub lifetime: Arc<()>,
    pub cancel: Option<watch::Receiver<bool>>,
    pub steering: Option<SteeringQueue>,
    // Pixel buffers belong to the turn and never enter chat or the global frame ledger.
    pixels: Arc<Mutex<std::collections::VecDeque<(String, Arc<image::RgbImage>)>>>,
    consumed: Arc<Mutex<std::collections::VecDeque<(String, Vec<u8>)>>>,
    frames: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}
#[derive(Clone)]
pub struct Lease {
    life: Weak<()>,
    generation: u64,
    cancel: Option<watch::Receiver<bool>>,
    steering: Option<SteeringQueue>,
}
impl Lease {
    pub fn valid(&self) -> bool {
        self.life.strong_count() > 0
            && self.generation == generation()
            && !self.cancel.as_ref().is_some_and(|r| *r.borrow())
            && !self.steering.as_ref().is_some_and(|q| q.has_pending())
    }
}
tokio::task_local! {pub static TURN:Session;}
impl Session {
    pub fn new(cancel: Option<watch::Receiver<bool>>, steering: Option<SteeringQueue>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            generation: generation(),
            lifetime: Arc::new(()),
            cancel,
            steering,
            once: None,
            consecutive_no_change: Arc::new(AtomicU8::new(0)),
            pixels: Default::default(),
            consumed: Default::default(),
            frames: Default::default(),
        }
    }
    pub fn lease(&self) -> Lease {
        Lease {
            life: Arc::downgrade(&self.lifetime),
            generation: self.generation,
            cancel: self.cancel.clone(),
            steering: self.steering.clone(),
        }
    }
    /// Refresh the control session lease after the user sends a new steering
    /// instruction or follow-up command so observation and control tools can
    /// resume cleanly after an earlier interruption.
    pub fn renew(&mut self) {
        self.lifetime = Arc::new(());
        self.id = uuid::Uuid::new_v4().to_string();
        self.generation = generation();
        self.reset_no_change();
    }
    pub fn consecutive_no_change(&self) -> u8 {
        self.consecutive_no_change.load(Ordering::Acquire)
    }
    pub fn reset_no_change(&self) {
        self.consecutive_no_change.store(0, Ordering::Release);
    }
    pub fn keep_pixels(&self, key: &str, rgb: image::RgbImage) {
        const MAX: usize = 48 * 1024 * 1024;
        if rgb.len() > MAX {
            return;
        }
        let mut entries = self.pixels.lock().unwrap_or_else(|e| e.into_inner());
        while entries.len() >= 8
            || entries.iter().map(|(_, img)| img.len()).sum::<usize>() + rgb.len() > MAX
        {
            entries.pop_front();
        }
        entries.push_back((key.to_owned(), Arc::new(rgb)));
    }
    pub fn pixels(&self, key: &str) -> Option<Arc<image::RgbImage>> {
        self.pixels
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|(id, _)| id == key)
            .map(|(_, v)| v.clone())
    }
    pub fn clear_pixels(&self) {
        self.pixels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    pub fn image(&self, bytes: Vec<u8>) -> String {
        let key = format!("gestu-frame:{}.jpg", uuid::Uuid::new_v4());
        let mut store = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if store.len() >= 16 {
            store.clear();
        }
        store.insert(key.clone(), bytes);
        key
    }
    /// Previously attached frames may be inspected during the same turn only.
    pub fn saved_image(&self, key: &str) -> Option<Vec<u8>> {
        self.consumed
            .lock()
            .ok()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }
    pub fn read(&self, key: &str) -> std::io::Result<Vec<u8>> {
        if key.starts_with("gestu-frame:") {
            let bytes = self
                .frames
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(key)
                .ok_or(std::io::ErrorKind::NotFound)?;
            if bytes.len() <= 4 * 1024 * 1024 {
                let mut cache = self.consumed.lock().unwrap_or_else(|e| e.into_inner());
                if cache.len() >= 6 {
                    cache.pop_front();
                }
                cache.push_back((key.into(), bytes.clone()));
            }
            Ok(bytes)
        } else {
            std::fs::read(key)
        }
    }
}
pub fn active() -> bool {
    TURN.try_with(|s| s.lease().valid()).unwrap_or(true)
}
pub fn is_control(name: &str) -> bool {
    name.starts_with("desktop_") || name.starts_with("browser_")
}

/// Read-only desktop/browser observation calls that gather live screen, window,
/// UIA, or tab/page state without mutating OS or browser state.
pub fn is_control_observation_call(name: &str, arguments: &str) -> bool {
    match name {
        "desktop_observe"
        | "desktop_screenshot"
        | "desktop_ui_tree"
        | "desktop_active_window"
        | "desktop_list_windows"
        | "desktop_list_apps"
        | "browser_screenshot"
        | "browser_snapshot"
        | "browser_read" => true,
        "browser_tabs" => {
            let trimmed = arguments.trim();
            if trimmed.is_empty() {
                return true;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                return false;
            };
            match v.get("action").and_then(|a| a.as_str()) {
                None => true,
                Some(action) => matches!(
                    action.trim().to_ascii_lowercase().as_str(),
                    "" | "list" | "list_profiles"
                ),
            }
        }
        _ => false,
    }
}

/// Mutating desktop/browser control calls (including `desktop_act`,
/// `desktop_window`, `desktop_launch_app`, mouse/keyboard input, UIA actions,
/// and mutating browser actions) as opposed to read-only observations.
pub fn is_mutating_control_call(name: &str, arguments: &str) -> bool {
    is_control(name) && !is_control_observation_call(name, arguments)
}

pub const NO_CHANGE_HINT_TIER_1: &str =
    "No visible change detected: run desktop_ui_tree(show_diff=true) or desktop_observe to refresh state/marks";
pub const NO_CHANGE_HINT_TIER_2: &str =
    "2 consecutive no-change actions: switch modality/level — try desktop_ui_action (Level 4), desktop_window(action=\"show_background\"|\"focus\") if minimized/unfocused, keyboard shortcut, or zoom crop instead of repeating the same click";
pub const NO_CHANGE_HINT_TIER_3: &str =
    "3+ no-change actions: stop retrying this target, inspect desktop_list_windows for focus/minimization/popups/unsupported_framework/UIPI elevation, and re-plan";

pub const OBSERVE_ONLY_POLL_HINT_TIER_1: &str =
    "You have observed/polled 3+ times in a row without acting. If you are waiting on the user (login, 2FA, captcha, OAuth) or a long process, stop polling and ask the user; otherwise take action now.";
pub const OBSERVE_ONLY_POLL_HINT_TIER_2: &str =
    "STOP polling screenshots/windows — either act with a concrete step or return control to the user now.";
pub const SINGLE_DESKTOP_PINGPONG_HINT: &str =
    "Tip: batch consecutive steps on the same window (multiple fields, click+type+enter, menu clicks) into a single desktop_act call, and reuse window_id from new_windows returned by actions instead of calling desktop_list_windows.";
pub const REPEATED_SHELL_PROBE_HINT: &str =
    "Combine related inspection commands into one PowerShell script instead of running one command per turn.";

/// Returns the tiered `_harness_hint` message for a consecutive no-change streak.
pub fn no_change_loop_breaker_hint(consecutive_no_change: u8) -> Option<&'static str> {
    match consecutive_no_change {
        0 => None,
        1 => Some(NO_CHANGE_HINT_TIER_1),
        2 => Some(NO_CHANGE_HINT_TIER_2),
        _ => Some(NO_CHANGE_HINT_TIER_3),
    }
}

fn is_desktop_observe_only_tool(name: &str) -> bool {
    matches!(
        name,
        "desktop_screenshot"
            | "desktop_observe"
            | "desktop_list_windows"
            | "desktop_ui_tree"
            | "desktop_active_window"
    )
}

/// Turn-level loop & anti-pattern tracker injecting concise, KV-cache-friendly `_harness_hint`
/// nudges directly into tool results when the model stalls in observe-only polling loops,
/// single-step desktop ping-pong, or one-command-per-turn shell probing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlLoopTracker {
    pub consecutive_observe_only: u32,
    pub consecutive_single_desktop_steps: u32,
    pub consecutive_single_shell_calls: u32,
}

impl ControlLoopTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.consecutive_observe_only = 0;
        self.consecutive_single_desktop_steps = 0;
        self.consecutive_single_shell_calls = 0;
    }

    /// Updates all streak counters for one tool-call iteration and returns the highest-priority
    /// `_harness_hint` to inject (if any).
    pub fn record_iteration(&mut self, calls: &[ToolCallRecord]) -> Option<&'static str> {
        if calls.is_empty() {
            self.reset();
            return None;
        }

        // 1. Observation-only polling loop breaker.
        if calls.iter().all(|c| is_desktop_observe_only_tool(&c.name)) {
            self.consecutive_observe_only = self.consecutive_observe_only.saturating_add(1);
        } else {
            self.consecutive_observe_only = 0;
        }

        // 2. Single-step desktop ping-pong nudge (resets on desktop_act, parallel calls, or non-desktop work).
        if calls.len() == 1
            && calls[0].name.starts_with("desktop_")
            && calls[0].name != "desktop_act"
        {
            self.consecutive_single_desktop_steps =
                self.consecutive_single_desktop_steps.saturating_add(1);
        } else {
            self.consecutive_single_desktop_steps = 0;
        }

        // 3. Repeated single-command shell probe nudge.
        if calls.len() == 1 && calls[0].name == "execute_shell_command" {
            self.consecutive_single_shell_calls =
                self.consecutive_single_shell_calls.saturating_add(1);
        } else {
            self.consecutive_single_shell_calls = 0;
        }

        if self.consecutive_observe_only >= 5 {
            Some(OBSERVE_ONLY_POLL_HINT_TIER_2)
        } else if self.consecutive_observe_only >= 3 {
            Some(OBSERVE_ONLY_POLL_HINT_TIER_1)
        } else if self.consecutive_single_desktop_steps > 0
            && self.consecutive_single_desktop_steps % 6 == 0
        {
            Some(SINGLE_DESKTOP_PINGPONG_HINT)
        } else if self.consecutive_single_shell_calls >= 4 {
            Some(REPEATED_SHELL_PROBE_HINT)
        } else {
            None
        }
    }
}

/// Injects `_harness_hint` into a JSON-object tool result string without overwriting any
/// existing `_harness_hint` (merging with ` | ` when another hint is already present).
pub fn attach_harness_hint(content: &mut String, hint: &str) -> bool {
    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    let Some(obj) = val.as_object_mut() else {
        return false;
    };
    match obj.get("_harness_hint").and_then(serde_json::Value::as_str) {
        Some(existing) if existing.contains(hint) => return true,
        Some(existing) if !existing.trim().is_empty() => {
            let merged = format!("{existing} | {hint}");
            obj.insert("_harness_hint".into(), json!(merged));
        }
        _ => {
            obj.insert("_harness_hint".into(), json!(hint));
        }
    }
    *content = val.to_string();
    true
}

#[cfg(test)]
static TEST_GEN_LOCK: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn images_are_consumed_once_and_watches_expire() {
        let _gen_write = TEST_GEN_LOCK.write().await;
        let (stop, rx) = watch::channel(false);
        let s = Session::new(Some(rx), None);
        let lease = s.lease();
        let key = s.image(vec![1, 2, 3]);
        assert_eq!(s.read(&key).unwrap(), vec![1, 2, 3]);
        assert!(s.read(&key).is_err());
        assert_eq!(s.saved_image(&key), Some(vec![1, 2, 3]));
        assert!(Session::new(None, None).saved_image(&key).is_none());
        assert!(lease.valid());
        stop.send(true).unwrap();
        assert!(!lease.valid());
        let owner = Session::new(None, None);
        let lease = owner.lease();
        drop(owner);
        assert!(!lease.valid());
        let mut s2 = Session::new(None, None);
        assert!(s2.lease().valid());
        interrupt();
        assert!(!s2.lease().valid());
        s2.renew();
        assert!(s2.lease().valid());
    }
}

use crate::engine::{ToolExecutionOutput, ToolExecutor};
use gestu_storage::models::ToolCallRecord;
use serde_json::json;

/// The model may opt into a short local receipt for the last, single
/// click. A delivery receipt does not verify an application-level outcome.
pub(crate) fn click_receipt(name: &str, args: &str, output: &ToolExecutionOutput) -> bool {
    if !output.succeeded || output.tool_name != name {
        return false;
    }
    let expected = match name {
        "desktop_click" => "inserted",
        "browser_click" => "dispatched",
        _ => return false,
    };
    let (Ok(a), Ok(v)) = (
        serde_json::from_str::<serde_json::Value>(args),
        serde_json::from_str::<serde_json::Value>(&output.content),
    ) else {
        return false;
    };
    a["finish"] == true
        && a["observe"] != true
        && a["hover_only"] != true
        && a["end_x"].is_null()
        && a["end_y"].is_null()
        && v["success"] == true
        && v["delivery"] == expected
        && v["error"].is_null()
        && v["observation_error"].is_null()
        && v["hovered"] != true
        && v["verification"] != "condition_unconfirmed"
        && (a["expect_text"].is_null() || v["verification"] == "expected_text_found")
        && (a["expect_title"].is_null() || v["verification"] == "expected_title_found")
}

/// Final replies can quote only the exact condition the tool verified, never
/// arbitrary page text or an unverified model assertion.
pub(crate) fn receipt_text(name: &str, args: &str, out: &ToolExecutionOutput) -> Option<String> {
    if !click_receipt(name, args, out) {
        return None;
    }
    let a: serde_json::Value = serde_json::from_str(args).ok()?;
    if a["report_expected"] != true {
        return Some("Done.".into());
    }
    let text = a["expect_text"]
        .as_str()
        .or_else(|| a["expect_title"].as_str())?;
    if text.trim().is_empty() || text.len() > 256 || text.chars().any(char::is_control) {
        return None;
    }
    Some(text.to_owned())
}

#[cfg(test)]
#[test]
fn only_returns_a_verified_final_value() {
    let mut out = ToolExecutionOutput {
        tool_call_id: "x".into(),
        tool_name: "desktop_click".into(),
        succeeded: true,
        duration_ms: 1,
        content: json!({"success":true,"delivery":"inserted","verification":"unknown"}).to_string(),
    };
    let args = r#"{"finish":true,"report_expected":true,"expect_text":"Saved"}"#;
    assert_eq!(receipt_text("desktop_click", args, &out), None);
    out.content =
        json!({"success":true,"delivery":"inserted","verification":"expected_text_found"})
            .to_string();
    assert_eq!(
        receipt_text("desktop_click", args, &out).as_deref(),
        Some("Saved")
    );
    assert_eq!(
        receipt_text(
            "desktop_click",
            r#"{"report_expected":true,"finish":true}"#,
            &out
        ),
        None
    );
    out.succeeded = false;
    assert_eq!(receipt_text("desktop_click", args, &out), None);
}

#[cfg(test)]
#[test]
fn receipt_requires_explicit_final_click_and_known_delivery() {
    let mut out = ToolExecutionOutput {
        tool_call_id: "a".into(),
        tool_name: "browser_click".into(),
        content: json!({"success":true,"delivery":"dispatched"}).to_string(),
        duration_ms: 1,
        succeeded: true,
    };
    let done = r#"{"index":1,"finish":true}"#;
    assert!(click_receipt("browser_click", done, &out));
    for args in [
        "{}",
        r#"{"finish":true,"hover_only":true}"#,
        r#"{"finish":true,"expect_text":"sent"}"#,
        r#"{"finish":true,"observe":true}"#,
    ] {
        assert!(!click_receipt("browser_click", args, &out));
    }
    out.succeeded = false;
    assert!(!click_receipt("browser_click", done, &out));
    out.succeeded = true;
    out.tool_name = "desktop_click".into();
    assert!(!click_receipt("desktop_click", done, &out));
    out.content = json!({"success":true,"delivery":"inserted"}).to_string();
    assert!(click_receipt("desktop_click", done, &out));
}

/// A user-specified one-click budget outlives individual frame and intent IDs.
/// Applied only to explicit single-click instructions. Other tasks (e.g.
/// entering a number on a keypad) may legitimately repeat a control.
fn one_click_request(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let mut clicks = words
        .iter()
        .enumerate()
        .filter(|(_, w)| matches!(**w, "click" | "tap" | "press"));
    let Some((at, _)) = clicks.next() else {
        return false;
    };
    if clicks.next().is_some()
        || words.iter().any(|w| {
            matches!(
                *w,
                "each" | "twice" | "repeat" | "double" | "multiple" | "until" | "every"
            )
        })
    {
        return false;
    }
    let after = &words[at + 1..];
    let single = at > 0 && matches!(words[at - 1], "single" | "one");
    single
        || after.windows(2).any(|p| p == ["one", "time"])
        || after.iter().enumerate().any(|(i, w)| {
            *w == "once"
                && after.get(i + 1).is_none_or(|v| {
                    !matches!(
                        *v,
                        "it" | "the"
                            | "you"
                            | "there"
                            | "this"
                            | "that"
                            | "ready"
                            | "visible"
                            | "loaded"
                    )
                })
        })
}
impl Session {
    pub(crate) fn user_instruction(&mut self, text: &str) {
        self.once = one_click_request(text).then(Default::default);
    }
    fn block_click(&self, call: &ToolCallRecord) -> bool {
        let Some(sent) = &self.once else { return false };
        if !matches!(call.name.as_str(), "browser_click" | "desktop_click") {
            return false;
        }
        let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
            return false;
        };
        args["hover_only"] != true
            && args["end_x"].is_null()
            && (args["double"] == true || sent.load(Ordering::Acquire))
    }
    fn record_click(&self, call: &ToolCallRecord, out: &ToolExecutionOutput) {
        let Some(sent) = &self.once else { return };
        if !matches!(call.name.as_str(), "browser_click" | "desktop_click")
            || call.name != out.tool_name
        {
            return;
        }
        let Ok(a) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
            return;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&out.content) else {
            return;
        };
        if a["hover_only"] != true
            && a["end_x"].is_null()
            && v["hovered"] != true
            && matches!(v["delivery"].as_str(), Some("inserted" | "dispatched"))
        {
            sent.store(true, Ordering::Release);
        }
    }

    /// 3-tier No-Change Loop Breaker for mutating `desktop_*` actions:
    /// - Resets `consecutive_no_change` to `0` on any successful desktop observation
    ///   (`desktop_observe`, `desktop_screenshot`, `desktop_list_windows`, etc.) or any
    ///   mutating desktop outcome reporting a real visual/window change.
    /// - Increments `consecutive_no_change` when a mutating desktop result JSON reports
    ///   `no_visible_change == true` or (`visual_diff_pct < 0.05 && !window_changed`), and
    ///   attaches `_harness_hint` guidance for tiers 1, 2, and 3+.
    pub fn record_desktop_outcome(
        &self,
        call: &ToolCallRecord,
        out: &mut ToolExecutionOutput,
    ) -> Option<&'static str> {
        if !call.name.starts_with("desktop_") {
            return None;
        }
        if is_control_observation_call(&call.name, &call.arguments) {
            if out.succeeded {
                self.reset_no_change();
            }
            return None;
        }
        let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&out.content) else {
            return None;
        };
        if !val.is_object() {
            return None;
        }
        let window_changed = val
            .get("window_changed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let explicit_no_change = val
            .get("no_visible_change")
            .and_then(serde_json::Value::as_bool);
        let visual_diff_pct = val
            .get("visual_diff_pct")
            .and_then(serde_json::Value::as_f64);
        let visual_change = val
            .get("visual_change")
            .and_then(serde_json::Value::as_bool);

        let reported_no_change = explicit_no_change == Some(true)
            || (explicit_no_change != Some(false)
                && visual_diff_pct.is_some_and(|pct| pct.is_finite() && pct < 0.05)
                && !window_changed);
        if reported_no_change {
            let mut cur = self.consecutive_no_change.load(Ordering::Acquire);
            let next = loop {
                let next = cur.saturating_add(1);
                match self.consecutive_no_change.compare_exchange_weak(
                    cur,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break next,
                    Err(actual) => cur = actual,
                }
            };
            if let Some(hint) = no_change_loop_breaker_hint(next) {
                val["_harness_hint"] = json!(hint);
                out.content = val.to_string();
                return Some(hint);
            }
            return None;
        }

        let reported_real_change = explicit_no_change == Some(false)
            || window_changed
            || visual_diff_pct.is_some_and(|pct| pct.is_finite() && pct >= 0.05)
            || visual_change == Some(true);
        if reported_real_change {
            self.reset_no_change();
        }
        None
    }
}
#[cfg(test)]
#[test]
fn explicit_click_budget_survives_fresh_frames_and_observations() {
    for text in [
        "Click the moving icon once.",
        "Please tap once",
        "Give it a single click.",
    ] {
        assert!(one_click_request(text));
    }
    for text in [
        "Click A then click B",
        "Click each once",
        "Click once the app is ready",
        "Enter 100",
        "Click 0 twice",
        "Once loaded, click here",
    ] {
        assert!(!one_click_request(text));
    }
    let mut s = Session::new(None, None);
    s.user_instruction("Click the circle once and describe the change.");
    let mut call = ToolCallRecord {
        id: "1".into(),
        name: "desktop_click".into(),
        arguments: r#"{"observe":true}"#.into(),
        thought_signature: None,
        responses_reasoning_items: None,
    };
    let mut out = ToolExecutionOutput {
        tool_call_id: "1".into(),
        tool_name: call.name.clone(),
        duration_ms: 0,
        succeeded: false,
        content: r#"{"error":"Target no longer visible"}"#.into(),
    };
    s.record_click(&call, &out);
    assert!(!s.block_click(&call));
    out.content = r#"{"delivery":"inserted","verification":"condition_unconfirmed"}"#.into();
    s.record_click(&call, &out);
    call.arguments = r#"{"frame_id":"later","intent_id":"again"}"#.into();
    assert!(s.block_click(&call));
    call.name = "desktop_screenshot".into();
    assert!(!s.block_click(&call));
    s.user_instruction("Click again");
    call.name = "desktop_click".into();
    assert!(!s.block_click(&call));
}

pub(crate) async fn execute_ordered(
    control_session: &Session,
    exec: &dyn ToolExecutor,
    calls: &[ToolCallRecord],
    exec_indices: &[usize],
) -> Vec<ToolExecutionOutput> {
    let all_read_only = exec_indices.iter().all(|&idx| {
        let call = &calls[idx];
        if is_control(&call.name) {
            is_control_observation_call(&call.name, &call.arguments)
        } else {
            !exec.is_write_tool(&call.name)
        }
    });
    let screenshot_calls = exec_indices
        .iter()
        .filter(|&&idx| {
            matches!(
                calls[idx].name.as_str(),
                "desktop_observe" | "desktop_screenshot" | "browser_screenshot"
            )
        })
        .count();
    if exec_indices.len() > 1 && all_read_only && screenshot_calls <= 1 {
        if !control_session.lease().valid() {
            let interrupted_by_user = control_session.generation != generation();
            let err = if interrupted_by_user {
                "Control was interrupted by the user. Pause and wait for the user's next instruction before controlling the browser or desktop again."
            } else {
                "Sequence stopped. Reobserve before continuing."
            };
            return exec_indices
                .iter()
                .map(|&idx| {
                    let call = &calls[idx];
                    ToolExecutionOutput {
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        succeeded: false,
                        duration_ms: 0,
                        content: json!({"success": false, "error": err}).to_string(),
                    }
                })
                .collect();
        }
        return futures::future::join_all(exec_indices.iter().map(|&idx| {
            let call = &calls[idx];
            let session = control_session.clone();
            async move {
                let mut out = if is_control(&call.name) {
                    TURN.scope(session.clone(), exec.execute_tool(call)).await
                } else {
                    exec.execute_tool(call).await
                };
                session.record_desktop_outcome(call, &mut out);
                out
            }
        }))
        .await;
    }

    // Drop the input lock around non-control tools. They can themselves run agents.
    let mut owner = None;
    let mut results = Vec::with_capacity(exec_indices.len());
    let mut blocked = false;
    for &idx in exec_indices {
        let call = &calls[idx];
        let lease_valid = control_session.lease().valid();
        let is_observation = is_control_observation_call(&call.name, &call.arguments);
        if !lease_valid || (blocked && !is_observation) {
            let interrupted_by_user =
                !lease_valid && control_session.generation != generation();
            let err = if interrupted_by_user {
                "Control was interrupted by the user. Pause and wait for the user's next instruction before controlling the browser or desktop again."
            } else {
                "Sequence stopped. Reobserve before continuing."
            };
            results.push(ToolExecutionOutput {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                succeeded: false,
                duration_ms: 0,
                content: json!({"success": false, "error": err}).to_string(),
            });
            continue;
        }
        if control_session.block_click(call) {
            results.push(ToolExecutionOutput{
                tool_call_id:call.id.clone(),tool_name:call.name.clone(),duration_ms:0,succeeded:false,
                content:json!({"success":false,"error":"Only one click was requested. Do not repeat input. Report the observed result or uncertainty."}).to_string(),
            });
            blocked = true;
            continue;
        }
        let mut out = if crate::control::is_control(&call.name) {
            if owner.is_none() {
                owner = Some(crate::control::CONTROL_LOCK.lock().await);
            }
            crate::control::TURN
                .scope(control_session.clone(), exec.execute_tool(call))
                .await
        } else {
            drop(owner.take());
            exec.execute_tool(call).await
        };
        control_session.record_click(call, &out);
        control_session.record_desktop_outcome(call, &mut out);
        if !out.succeeded || receipt_text(&call.name, &call.arguments, &out).is_some() {
            blocked = true;
        }
        results.push(out);
    }
    results
}

#[cfg(test)]
mod ordering {
    use super::*;
    struct Recorder(Mutex<Vec<String>>);
    impl ToolExecutor for Recorder {
        fn tool_schemas(&self) -> Vec<crate::stream::ToolSchema> {
            Vec::new()
        }
        fn is_write_tool(&self, _: &str) -> bool {
            true
        }
        fn execute_tool<'a>(
            &'a self,
            c: &'a ToolCallRecord,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolExecutionOutput> + Send + 'a>>
        {
            Box::pin(async move {
                assert!(TURN.try_with(|_| ()).is_ok());
                self.0.lock().unwrap().push(c.id.clone());
                tokio::task::yield_now().await;
                ToolExecutionOutput {
                    tool_call_id: c.id.clone(),
                    tool_name: c.name.clone(),
                    succeeded: !c.id.ends_with('2'),
                    duration_ms: 0,
                    content: "{}".into(),
                }
            })
        }
    }
    #[tokio::test]
    async fn orders_input_through_observation_and_blocks_after_failure() {
        let _gen_read = TEST_GEN_LOCK.read().await;
        let recorder = Recorder(Mutex::new(Vec::new()));
        let calls = |prefix: &str| {
            [
                "desktop_click",
                "desktop_screenshot",
                "browser_click",
                "browser_type",
            ]
            .iter()
            .enumerate()
            .map(|(i, name)| ToolCallRecord {
                id: format!("{prefix}{i}"),
                name: name.to_string(),
                arguments: "{}".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            })
            .collect::<Vec<_>>()
        };
        let (a, b) = (calls("a"), calls("b"));
        let (s, t) = (Session::new(None, None), Session::new(None, None));
        let (one, two) = tokio::join!(
            execute_ordered(&s, &recorder, &a, &[0, 1, 2, 3]),
            execute_ordered(&t, &recorder, &b, &[0, 1, 2, 3])
        );
        for results in [one, two] {
            assert_eq!(
                results.iter().map(|r| r.succeeded).collect::<Vec<_>>(),
                [true, true, false, false]
            );
        }
        let log = recorder.0.into_inner().unwrap();
        assert!(
            log == ["a0", "a1", "a2", "b0", "b1", "b2"]
                || log == ["b0", "b1", "b2", "a0", "a1", "a2"]
        );
    }

    #[tokio::test]
    async fn failed_mutation_blocks_subsequent_mutations_but_runs_trailing_observations() {
        let _gen_read = TEST_GEN_LOCK.read().await;
        struct FailFirstRecorder(Mutex<Vec<String>>);
        impl ToolExecutor for FailFirstRecorder {
            fn tool_schemas(&self) -> Vec<crate::stream::ToolSchema> {
                Vec::new()
            }
            fn is_write_tool(&self, name: &str) -> bool {
                !is_control_observation_call(name, "{}")
            }
            fn execute_tool<'a>(
                &'a self,
                c: &'a ToolCallRecord,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolExecutionOutput> + Send + 'a>>
            {
                Box::pin(async move {
                    assert!(TURN.try_with(|_| ()).is_ok());
                    self.0.lock().unwrap().push(c.id.clone());
                    ToolExecutionOutput {
                        tool_call_id: c.id.clone(),
                        tool_name: c.name.clone(),
                        succeeded: c.id != "c0",
                        duration_ms: 0,
                        content: if c.id == "c0" {
                            r#"{"success":false,"error":"Window target covered"}"#.into()
                        } else {
                            r#"{"success":true}"#.into()
                        },
                    }
                })
            }
        }

        let mk = |id: &str, name: &str, args: &str| ToolCallRecord {
            id: id.into(),
            name: name.into(),
            arguments: args.into(),
            thought_signature: None,
            responses_reasoning_items: None,
        };
        let calls = vec![
            mk("c0", "desktop_click", r#"{"x":10,"y":10}"#),
            mk("c1", "desktop_type_text", r#"{"text":"hello"}"#),
            mk("c2", "desktop_screenshot", "{}"),
            mk("c3", "desktop_list_windows", "{}"),
            mk("c4", "browser_tabs", r#"{"action":"list"}"#),
            mk("c5", "browser_tabs", r#"{"action":"close","index":1}"#),
            mk("c6", "desktop_window", r#"{"action":"focus","window_title":"Notepad"}"#),
            mk("c7", "desktop_launch_app", r#"{"app":"notepad"}"#),
        ];
        let exec = FailFirstRecorder(Mutex::new(Vec::new()));
        let session = Session::new(None, None);
        let indices: Vec<usize> = (0..calls.len()).collect();
        let results = execute_ordered(&session, &exec, &calls, &indices).await;

        // c0 ran & failed; c1 blocked; c2, c3, c4 observations ran & succeeded;
        // c5 (mutating browser_tabs), c6 (desktop_window), c7 (desktop_launch_app) remained blocked.
        assert_eq!(
            results.iter().map(|r| r.succeeded).collect::<Vec<_>>(),
            vec![false, false, true, true, true, false, false, false]
        );
        assert!(results[1].content.contains("Sequence stopped"));
        assert!(results[5].content.contains("Sequence stopped"));
        assert!(results[6].content.contains("Sequence stopped"));
        assert!(results[7].content.contains("Sequence stopped"));
        assert_eq!(
            exec.0.into_inner().unwrap(),
            vec!["c0", "c2", "c3", "c4"]
        );
    }

    #[tokio::test]
    async fn user_interrupt_and_cancel_still_block_trailing_observations() {
        let _gen_read = TEST_GEN_LOCK.read().await;
        let recorder = Recorder(Mutex::new(Vec::new()));
        let calls = vec![
            ToolCallRecord {
                id: "obs0".into(),
                name: "desktop_screenshot".into(),
                arguments: "{}".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            },
            ToolCallRecord {
                id: "obs1".into(),
                name: "desktop_list_windows".into(),
                arguments: "{}".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            },
        ];

        // 1. User cancel watch channel stops even pure read-only observations.
        let (stop, rx) = watch::channel(true);
        let cancelled = Session::new(Some(rx), None);
        let out_cancel = execute_ordered(&cancelled, &recorder, &calls, &[0, 1]).await;
        assert!(out_cancel.iter().all(|r| !r.succeeded));
        drop(stop);

        // 2. Generation mismatch (simulating user interrupt hotkey/stop) produces user-interrupt error.
        let mut interrupted = Session::new(None, None);
        interrupted.generation = interrupted.generation.saturating_sub(1);
        let out_int = execute_ordered(&interrupted, &recorder, &calls, &[0, 1]).await;
        assert!(out_int.iter().all(|r| !r.succeeded));
        assert!(out_int[0].content.contains("interrupted by the user"));
        assert!(out_int[1].content.contains("interrupted by the user"));
        assert!(recorder.0.into_inner().unwrap().is_empty());
    }

    #[tokio::test]
    async fn observation_classification_and_pure_readonly_batch_execution() {
        let _gen_read = TEST_GEN_LOCK.read().await;
        assert!(is_control("desktop_list_windows"));
        assert!(is_control("desktop_list_apps"));
        assert!(is_control("desktop_window"));
        assert!(is_control("desktop_launch_app"));
        assert!(is_control_observation_call("desktop_list_windows", "{}"));
        assert!(is_control_observation_call("desktop_list_apps", "{}"));
        assert!(is_control_observation_call("desktop_screenshot", "{}"));
        assert!(is_control_observation_call("desktop_ui_tree", "{}"));
        assert!(is_control_observation_call("desktop_active_window", "{}"));
        assert!(is_control_observation_call("browser_screenshot", "{}"));
        assert!(is_control_observation_call("browser_snapshot", "{}"));
        assert!(is_control_observation_call("browser_tabs", "{}"));
        assert!(is_control_observation_call(
            "browser_tabs",
            r#"{"action":"list"}"#
        ));
        assert!(is_control_observation_call(
            "browser_tabs",
            r#"{"action":"list_profiles"}"#
        ));
        assert!(!is_control_observation_call(
            "browser_tabs",
            r#"{"action":"close","index":1}"#
        ));
        assert!(!is_control_observation_call("desktop_window", "{}"));
        assert!(!is_control_observation_call("desktop_launch_app", "{}"));
        assert!(is_mutating_control_call("desktop_window", "{}"));
        assert!(is_mutating_control_call("desktop_launch_app", "{}"));
        assert!(!is_mutating_control_call("desktop_list_windows", "{}"));
        assert!(!is_mutating_control_call("desktop_list_apps", "{}"));

        struct ReadOnlyExec;
        impl ToolExecutor for ReadOnlyExec {
            fn tool_schemas(&self) -> Vec<crate::stream::ToolSchema> {
                Vec::new()
            }
            fn is_write_tool(&self, _: &str) -> bool {
                false
            }
            fn execute_tool<'a>(
                &'a self,
                c: &'a ToolCallRecord,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolExecutionOutput> + Send + 'a>>
            {
                Box::pin(async move {
                    if is_control(&c.name) {
                        assert!(TURN.try_with(|_| ()).is_ok());
                    }
                    ToolExecutionOutput {
                        tool_call_id: c.id.clone(),
                        tool_name: c.name.clone(),
                        succeeded: true,
                        duration_ms: 1,
                        content: json!({"success": true, "id": c.id}).to_string(),
                    }
                })
            }
        }

        let calls = vec![
            ToolCallRecord {
                id: "r0".into(),
                name: "desktop_list_windows".into(),
                arguments: "{}".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            },
            ToolCallRecord {
                id: "r1".into(),
                name: "desktop_ui_tree".into(),
                arguments: "{}".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            },
            ToolCallRecord {
                id: "r2".into(),
                name: "fs_read".into(),
                arguments: r#"{"path":"a.txt"}"#.into(),
                thought_signature: None,
                responses_reasoning_items: None,
            },
        ];
        let s = Session::new(None, None);
        let out = execute_ordered(&s, &ReadOnlyExec, &calls, &[0, 1, 2]).await;
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|r| r.succeeded));
        assert_eq!(out[0].tool_call_id, "r0");
        assert_eq!(out[1].tool_call_id, "r1");
        assert_eq!(out[2].tool_call_id, "r2");
    }

    #[tokio::test]
    async fn desktop_observe_is_readonly_and_desktop_act_is_mutating_after_failure() {
        let _gen_read = TEST_GEN_LOCK.read().await;
        assert!(is_control("desktop_observe"));
        assert!(is_control("desktop_act"));
        assert!(is_control_observation_call("desktop_observe", "{}"));
        assert!(!is_mutating_control_call("desktop_observe", "{}"));
        assert!(!is_control_observation_call("desktop_act", "{}"));
        assert!(is_mutating_control_call("desktop_act", "{}"));

        struct ActFailureExec(Mutex<Vec<String>>);
        impl ToolExecutor for ActFailureExec {
            fn tool_schemas(&self) -> Vec<crate::stream::ToolSchema> {
                Vec::new()
            }
            fn is_write_tool(&self, name: &str) -> bool {
                !is_control_observation_call(name, "{}")
            }
            fn execute_tool<'a>(
                &'a self,
                c: &'a ToolCallRecord,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolExecutionOutput> + Send + 'a>>
            {
                Box::pin(async move {
                    self.0.lock().unwrap().push(c.id.clone());
                    let ok = c.id != "act0";
                    ToolExecutionOutput {
                        tool_call_id: c.id.clone(),
                        tool_name: c.name.clone(),
                        succeeded: ok,
                        duration_ms: 1,
                        content: if ok {
                            json!({"success": true}).to_string()
                        } else {
                            json!({"success": false, "error": "Step failed"}).to_string()
                        },
                    }
                })
            }
        }

        let mk = |id: &str, name: &str| ToolCallRecord {
            id: id.into(),
            name: name.into(),
            arguments: "{}".into(),
            thought_signature: None,
            responses_reasoning_items: None,
        };
        let calls = vec![
            mk("act0", "desktop_act"),
            mk("act1", "desktop_act"),
            mk("obs0", "desktop_observe"),
        ];
        let exec = ActFailureExec(Mutex::new(Vec::new()));
        let session = Session::new(None, None);
        let results = execute_ordered(&session, &exec, &calls, &[0, 1, 2]).await;

        assert!(!results[0].succeeded);
        assert!(!results[1].succeeded);
        assert!(results[1].content.contains("Sequence stopped"));
        assert!(
            results[2].succeeded,
            "desktop_observe must never be blocked by Sequence stopped after a failed mutation"
        );
        assert_eq!(exec.0.into_inner().unwrap(), vec!["act0", "obs0"]);
    }

    #[tokio::test]
    async fn three_tier_no_change_loop_breaker_escalates_and_resets_cleanly() {
        let _gen_read = TEST_GEN_LOCK.read().await;
        struct ScriptedExec(Mutex<std::collections::VecDeque<serde_json::Value>>);
        impl ToolExecutor for ScriptedExec {
            fn tool_schemas(&self) -> Vec<crate::stream::ToolSchema> {
                Vec::new()
            }
            fn is_write_tool(&self, name: &str) -> bool {
                !is_control_observation_call(name, "{}")
            }
            fn execute_tool<'a>(
                &'a self,
                c: &'a ToolCallRecord,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolExecutionOutput> + Send + 'a>>
            {
                Box::pin(async move {
                    let body = self
                        .0
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or_else(|| json!({"success": true}));
                    ToolExecutionOutput {
                        tool_call_id: c.id.clone(),
                        tool_name: c.name.clone(),
                        succeeded: body["success"].as_bool().unwrap_or(true),
                        duration_ms: 1,
                        content: body.to_string(),
                    }
                })
            }
        }

        let mk = |id: &str, name: &str| ToolCallRecord {
            id: id.into(),
            name: name.into(),
            arguments: "{}".into(),
            thought_signature: None,
            responses_reasoning_items: None,
        };
        let exec = ScriptedExec(Mutex::new(std::collections::VecDeque::from([
            // 1. Tier 1 via explicit no_visible_change == true
            json!({"success": true, "no_visible_change": true, "visual_diff_pct": 0.0, "window_changed": false}),
            // 2. Non-observing desktop_click without visual diff fields keeps streak at 1
            json!({"success": true, "delivery": "inserted"}),
            // 3. Tier 2 via visual_diff_pct < 0.05 && !window_changed (no explicit flag)
            json!({"success": true, "visual_diff_pct": 0.02, "window_changed": false}),
            // 4. Tier 3 via explicit no_visible_change == true
            json!({"success": true, "no_visible_change": true}),
            // 5. Tier 4 still emits Tier 3+ hint
            json!({"success": true, "visual_diff_pct": 0.0, "window_changed": false}),
            // 6. desktop_observe resets consecutive_no_change to 0
            json!({"success": true, "frame_id": "f-fresh"}),
            // 7. Fresh tier 1 after reset
            json!({"success": true, "no_visible_change": true}),
            // 8. Real visual change (visual_diff_pct >= 0.05) resets to 0
            json!({"success": true, "visual_diff_pct": 3.4, "window_changed": false}),
            // 9. Fresh tier 1 again
            json!({"success": true, "no_visible_change": true}),
            // 10. Window change resets to 0 even when visual_diff_pct < 0.05
            json!({"success": true, "visual_diff_pct": 0.0, "window_changed": true}),
        ])));

        let mut session = Session::new(None, None);
        assert_eq!(session.consecutive_no_change(), 0);

        async fn run_one(
            s: &Session,
            exec_ref: &dyn ToolExecutor,
            id: &str,
            name: &str,
        ) -> serde_json::Value {
            let calls = vec![ToolCallRecord {
                id: id.into(),
                name: name.into(),
                arguments: "{}".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            }];
            let mut res = execute_ordered(s, exec_ref, &calls, &[0]).await;
            let out = res.remove(0);
            serde_json::from_str::<serde_json::Value>(&out.content).unwrap()
        }

        // Tier 1
        let v1 = run_one(&session, &exec, "t1", "desktop_act").await;
        assert_eq!(session.consecutive_no_change(), 1);
        assert_eq!(v1["_harness_hint"], NO_CHANGE_HINT_TIER_1);

        // Non-observing desktop_click does not change streak or attach hint
        let v_noop = run_one(&session, &exec, "t1b", "desktop_click").await;
        assert_eq!(session.consecutive_no_change(), 1);
        assert!(v_noop.get("_harness_hint").is_none());

        // Tier 2
        let v2 = run_one(&session, &exec, "t2", "desktop_click").await;
        assert_eq!(session.consecutive_no_change(), 2);
        assert_eq!(v2["_harness_hint"], NO_CHANGE_HINT_TIER_2);

        // Tier 3
        let v3 = run_one(&session, &exec, "t3", "desktop_act").await;
        assert_eq!(session.consecutive_no_change(), 3);
        assert_eq!(v3["_harness_hint"], NO_CHANGE_HINT_TIER_3);

        // Tier 4+ stays on Tier 3+ hint
        let v4 = run_one(&session, &exec, "t4", "desktop_act").await;
        assert_eq!(session.consecutive_no_change(), 4);
        assert_eq!(v4["_harness_hint"], NO_CHANGE_HINT_TIER_3);

        // Observation resets streak to 0
        let v_obs = run_one(&session, &exec, "t5", "desktop_observe").await;
        assert_eq!(session.consecutive_no_change(), 0);
        assert!(v_obs.get("_harness_hint").is_none());

        // Tier 1 again, then real visual diff resets to 0
        let v6 = run_one(&session, &exec, "t6", "desktop_act").await;
        assert_eq!(session.consecutive_no_change(), 1);
        assert_eq!(v6["_harness_hint"], NO_CHANGE_HINT_TIER_1);

        let v7 = run_one(&session, &exec, "t7", "desktop_act").await;
        assert_eq!(session.consecutive_no_change(), 0);
        assert!(v7.get("_harness_hint").is_none());

        // Tier 1 again, then window_changed resets to 0
        let v8 = run_one(&session, &exec, "t8", "desktop_act").await;
        assert_eq!(session.consecutive_no_change(), 1);
        assert_eq!(v8["_harness_hint"], NO_CHANGE_HINT_TIER_1);

        let v9 = run_one(&session, &exec, "t9", "desktop_act").await;
        assert_eq!(session.consecutive_no_change(), 0);
        assert!(v9.get("_harness_hint").is_none());

        // Renewing the session resets any active streak.
        let mut fake_out = ToolExecutionOutput {
            tool_call_id: "x".into(),
            tool_name: "desktop_act".into(),
            succeeded: true,
            duration_ms: 1,
            content: json!({"success": true, "no_visible_change": true}).to_string(),
        };
        session.record_desktop_outcome(&mk("x", "desktop_act"), &mut fake_out);
        assert_eq!(session.consecutive_no_change(), 1);
        session.renew();
        assert_eq!(session.consecutive_no_change(), 0);

        // Verify CUA escalation guidance is present in the tiered hints.
        assert!(NO_CHANGE_HINT_TIER_1.contains("show_diff=true"));
        assert!(NO_CHANGE_HINT_TIER_2.contains("show_background"));
        assert!(NO_CHANGE_HINT_TIER_2.contains("desktop_ui_action"));
        assert!(NO_CHANGE_HINT_TIER_3.contains("unsupported_framework"));
    }

    #[test]
    fn control_loop_tracker_breaks_observe_polling_ping_pong_and_shell_probing() {
        let mk = |name: &str| ToolCallRecord {
            id: "c".into(),
            name: name.into(),
            arguments: "{}".into(),
            thought_signature: None,
            responses_reasoning_items: None,
        };

        // 1. Observation-only polling breaker at 3 (Tier 1) and 5 (Tier 2), reset on action.
        let mut tracker = ControlLoopTracker::new();
        assert_eq!(tracker.record_iteration(&[mk("desktop_screenshot")]), None);
        assert_eq!(tracker.consecutive_observe_only, 1);
        assert_eq!(tracker.record_iteration(&[mk("desktop_list_windows")]), None);
        assert_eq!(tracker.consecutive_observe_only, 2);
        assert_eq!(
            tracker.record_iteration(&[mk("desktop_ui_tree")]),
            Some(OBSERVE_ONLY_POLL_HINT_TIER_1)
        );
        assert_eq!(tracker.consecutive_observe_only, 3);
        assert_eq!(
            tracker.record_iteration(&[mk("desktop_observe")]),
            Some(OBSERVE_ONLY_POLL_HINT_TIER_1)
        );
        assert_eq!(tracker.consecutive_observe_only, 4);
        assert_eq!(
            tracker.record_iteration(&[mk("desktop_screenshot")]),
            Some(OBSERVE_ONLY_POLL_HINT_TIER_2)
        );
        assert_eq!(tracker.consecutive_observe_only, 5);
        // Even at 6 observe-only polls, Tier 2 stop-polling takes precedence over ping-pong tip.
        assert_eq!(
            tracker.record_iteration(&[mk("desktop_screenshot")]),
            Some(OBSERVE_ONLY_POLL_HINT_TIER_2)
        );
        // Any acting call resets consecutive_observe_only.
        assert_eq!(tracker.record_iteration(&[mk("desktop_click")]), None);
        assert_eq!(tracker.consecutive_observe_only, 0);

        // 2. Single-step desktop ping-pong nudge at 6 & 12, reset on desktop_act / parallel / non-desktop.
        let mut pp = ControlLoopTracker::new();
        let single_seq = [
            "desktop_click",
            "desktop_ui_action",
            "desktop_list_windows",
            "desktop_type_text",
            "desktop_press_keys",
        ];
        for (i, name) in single_seq.iter().enumerate() {
            assert_eq!(
                pp.record_iteration(&[mk(name)]),
                None,
                "should not fire before 6th single step (i={i})"
            );
        }
        assert_eq!(pp.consecutive_single_desktop_steps, 5);
        assert_eq!(
            pp.record_iteration(&[mk("desktop_ui_action")]),
            Some(SINGLE_DESKTOP_PINGPONG_HINT)
        );
        assert_eq!(pp.consecutive_single_desktop_steps, 6);
        // Continues silently until 12th step.
        for _ in 0..5 {
            assert_eq!(pp.record_iteration(&[mk("desktop_click")]), None);
        }
        assert_eq!(
            pp.record_iteration(&[mk("desktop_press_keys")]),
            Some(SINGLE_DESKTOP_PINGPONG_HINT)
        );
        assert_eq!(pp.consecutive_single_desktop_steps, 12);

        // desktop_act resets single-step counter.
        assert_eq!(pp.record_iteration(&[mk("desktop_act")]), None);
        assert_eq!(pp.consecutive_single_desktop_steps, 0);

        // Parallel tool calls reset single-step counter.
        assert_eq!(pp.record_iteration(&[mk("desktop_click")]), None);
        assert_eq!(pp.consecutive_single_desktop_steps, 1);
        assert_eq!(
            pp.record_iteration(&[mk("desktop_list_windows"), mk("desktop_ui_tree")]),
            None
        );
        assert_eq!(pp.consecutive_single_desktop_steps, 0);

        // Non-desktop work resets single-step counter.
        assert_eq!(pp.record_iteration(&[mk("desktop_click")]), None);
        assert_eq!(pp.consecutive_single_desktop_steps, 1);
        assert_eq!(pp.record_iteration(&[mk("fs_read")]), None);
        assert_eq!(pp.consecutive_single_desktop_steps, 0);

        // 3. Repeated single shell probe nudge at >= 4, reset on non-shell or multi-call turn.
        let mut sh = ControlLoopTracker::new();
        for i in 1..=3 {
            assert_eq!(sh.record_iteration(&[mk("execute_shell_command")]), None);
            assert_eq!(sh.consecutive_single_shell_calls, i);
        }
        assert_eq!(
            sh.record_iteration(&[mk("execute_shell_command")]),
            Some(REPEATED_SHELL_PROBE_HINT)
        );
        assert_eq!(sh.consecutive_single_shell_calls, 4);
        assert_eq!(
            sh.record_iteration(&[mk("execute_shell_command")]),
            Some(REPEATED_SHELL_PROBE_HINT)
        );
        assert_eq!(sh.consecutive_single_shell_calls, 5);
        // Multi-call batch resets shell counter.
        assert_eq!(
            sh.record_iteration(&[mk("execute_shell_command"), mk("execute_shell_command")]),
            None
        );
        assert_eq!(sh.consecutive_single_shell_calls, 0);

        // 4. attach_harness_hint preserves existing _harness_hint when merging.
        let mut body = json!({"success": true}).to_string();
        assert!(attach_harness_hint(&mut body, SINGLE_DESKTOP_PINGPONG_HINT));
        let v1: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v1["_harness_hint"], SINGLE_DESKTOP_PINGPONG_HINT);

        let mut merged_body =
            json!({"success": true, "_harness_hint": NO_CHANGE_HINT_TIER_1}).to_string();
        assert!(attach_harness_hint(
            &mut merged_body,
            SINGLE_DESKTOP_PINGPONG_HINT
        ));
        let v2: serde_json::Value = serde_json::from_str(&merged_body).unwrap();
        let hint_str = v2["_harness_hint"].as_str().unwrap();
        assert!(hint_str.contains(NO_CHANGE_HINT_TIER_1));
        assert!(hint_str.contains(SINGLE_DESKTOP_PINGPONG_HINT));
    }
}
