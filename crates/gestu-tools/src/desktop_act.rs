//! Compound multi-action desktop macro tool (`desktop_act`).
//!
//! Validates all 1..=12 steps upfront BEFORE requesting ONE single `confirm_desktop`
//! approval gate, arms `activity::set_control_active(true)` via RAII guard for 60fps
//! Agent Cursor + user takeover detection, runs UFO2 pre-validation + UIPI + `control::check()`
//! before each step, stops cleanly with recovery observation on mid-sequence failure, and
//! finishes with adaptive settle + Set-of-Mark observation + `visual_diff_pct` /
//! `window_changed` / `no_visible_change` telemetry.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::control::{self, Frame};
use crate::desktop_control::{
    ControlActiveGuard, MAX_TYPED_CHARS, capture, confirm_desktop, desktop_error_json,
    execute_mark_click, input, native, parse_combo, read_active_window, read_active_window_for,
    target,
};
use crate::registry::{Tool, ToolContext, ToolEffect};

pub const MAX_MACRO_STEPS: usize = 12;
pub const DEFAULT_SETTLE_MS: u64 = 500;
pub const MAX_SETTLE_MS: u64 = 3000;
pub const NO_CHANGE_DIFF_PCT_THRESHOLD: f64 = 0.05;

#[derive(Debug, Clone, PartialEq)]
pub enum MacroOp {
    FocusWindow,
    LaunchApp,
    Click,
    MarkClick,
    MoveMouse,
    UiAction,
    TypeText,
    PressKeys,
    Scroll,
    Drag,
    WaitSettle,
}

impl MacroOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FocusWindow => "focus_window",
            Self::LaunchApp => "launch_app",
            Self::Click => "click",
            Self::MarkClick => "mark_click",
            Self::MoveMouse => "move_mouse",
            Self::UiAction => "ui_action",
            Self::TypeText => "type_text",
            Self::PressKeys => "press_keys",
            Self::Scroll => "scroll",
            Self::Drag => "drag",
            Self::WaitSettle => "wait_settle",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "focus_window" => Ok(Self::FocusWindow),
            "launch_app" => Ok(Self::LaunchApp),
            "click" => Ok(Self::Click),
            "mark_click" => Ok(Self::MarkClick),
            "move_mouse" | "move" => Ok(Self::MoveMouse),
            "ui_action" => Ok(Self::UiAction),
            "type_text" | "type" => Ok(Self::TypeText),
            "press_keys" | "keys" => Ok(Self::PressKeys),
            "scroll" => Ok(Self::Scroll),
            "drag" => Ok(Self::Drag),
            "wait_settle" => Ok(Self::WaitSettle),
            other => Err(format!(
                "Unknown step op '{other}'. Expected focus_window, launch_app, click, mark_click, move_mouse, ui_action, type_text, press_keys, scroll, drag, or wait_settle."
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedStep {
    pub index: usize,
    pub op: MacroOp,
    pub raw: Value,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct ValidatedMacro {
    pub steps: Vec<ValidatedStep>,
    pub summary: String,
    pub observe: bool,
    pub annotate: bool,
    pub max_marks: usize,
    pub settle_ms: u64,
    pub default_window: Option<(String, String)>,
}

fn extract_window_selector(v: &Value) -> Result<Option<(String, String)>, String> {
    let mut found: Option<(String, String)> = None;
    for key in ["window_id", "window_title", "process_name"] {
        if let Some(val) = v.get(key) {
            let s = val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Invalid {key} (expected non-empty string)"))?;
            if found.is_some() {
                return Err(
                    "Use only one of window_id, window_title, or process_name per target.".into(),
                );
            }
            found = Some((key.to_string(), s.to_string()));
        }
    }
    Ok(found)
}

fn validate_coord_space(v: &Value, step_idx: usize) -> Result<(), String> {
    if !matches!(
        v.get("coord_space").and_then(Value::as_str),
        None | Some("screen" | "screenshot" | "normalized")
    ) {
        return Err(format!(
            "Step {step_idx}: unknown coord_space (expected screen, screenshot, or normalized)."
        ));
    }
    Ok(())
}

fn validate_button(v: &Value, step_idx: usize, allow_middle: bool) -> Result<(), String> {
    if let Some(b) = v.get("button") {
        let s = b
            .as_str()
            .ok_or_else(|| format!("Step {step_idx}: invalid mouse button"))?;
        let ok = if allow_middle {
            matches!(s, "left" | "right" | "middle")
        } else {
            matches!(s, "left" | "right")
        };
        if !ok {
            return Err(format!("Step {step_idx}: unknown mouse button '{s}'."));
        }
    }
    Ok(())
}

fn validate_modifiers(v: &Value, step_idx: usize) -> Result<(), String> {
    if let Some(m) = v.get("modifiers") {
        let s = m
            .as_str()
            .ok_or_else(|| format!("Step {step_idx}: modifiers must be a string"))?;
        if !s.trim().is_empty() && parse_combo(&format!("{s}+a")).is_none() {
            return Err(format!("Step {step_idx}: unknown modifier '{s}'."));
        }
    }
    Ok(())
}

fn validate_number_coord(v: &Value, key: &str, step_idx: usize) -> Result<(), String> {
    if v.get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .is_none()
    {
        return Err(format!(
            "Step {step_idx}: missing or invalid numeric '{key}'."
        ));
    }
    Ok(())
}

fn validate_mark_id(v: &Value, step_idx: usize) -> Result<u32, String> {
    v.get("mark")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n >= 1)
        .ok_or_else(|| format!("Step {step_idx}: missing or invalid mark (expected integer >= 1)."))
}

fn validate_background_opt(v: &Value, step_idx: usize) -> Result<bool, String> {
    match v.get("background") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("Step {step_idx}: 'background' must be a boolean.")),
    }
}

fn validate_hold_ms_opt(v: &Value, step_idx: usize) -> Result<Option<u64>, String> {
    match v.get("hold_ms") {
        None | Some(Value::Null) => Ok(None),
        Some(val) => val
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("Step {step_idx}: 'hold_ms' must be a non-negative integer.")),
    }
}

/// Pure upfront validator for all `desktop_act` steps, executed BEFORE requesting confirmation
/// or mutating any desktop state.
pub fn validate_macro_args(args: &Value) -> Result<ValidatedMacro, String> {
    let default_window = extract_window_selector(args)?;
    let arr = args
        .get("steps")
        .and_then(Value::as_array)
        .ok_or("Missing required 'steps' array.")?;
    if arr.is_empty() {
        return Err("'steps' must contain at least 1 step.".into());
    }
    if arr.len() > MAX_MACRO_STEPS {
        return Err(format!(
            "Too many steps ({}): desktop_act supports 1..={MAX_MACRO_STEPS} steps per macro.",
            arr.len()
        ));
    }

    let observe = args["observe"].as_bool().unwrap_or(true);
    let annotate = args["annotate"].as_bool().unwrap_or(true);
    let max_marks = args["max_marks"]
        .as_u64()
        .unwrap_or(crate::som::DEFAULT_MAX_MARKS as u64)
        .clamp(1, crate::som::MAX_MARKS_CAP as u64) as usize;
    let settle_ms = args["settle_ms"]
        .as_u64()
        .unwrap_or(DEFAULT_SETTLE_MS)
        .min(MAX_SETTLE_MS);

    let mut validated = Vec::with_capacity(arr.len());
    let mut step_summaries = Vec::with_capacity(arr.len());

    for (idx, step) in arr.iter().enumerate() {
        if !step.is_object() {
            return Err(format!("Step {idx} must be a JSON object."));
        }
        let op_raw = step["op"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Step {idx}: missing 'op'."))?;
        let op = MacroOp::parse(op_raw)?;
        let step_win = extract_window_selector(step)?;

        let summary = match op {
            MacroOp::FocusWindow => {
                let raw_action = step["action"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("focus");
                let action = target::normalize_window_action(raw_action)
                    .map_err(|e| format!("Step {idx}: {e}"))?;
                if action == "snap" {
                    let s = step["snap"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("Step {idx}: action='snap' requires 'snap'."))?;
                    target::compute_snap_rect([0, 0, 1920, 1080], [0, 0, 800, 600], s)
                        .map_err(|e| format!("Step {idx}: {e}"))?;
                }
                if action == "move_resize" {
                    let any_geom = ["x", "y", "width", "height"]
                        .iter()
                        .any(|k| step.get(*k).is_some());
                    if !any_geom {
                        return Err(format!(
                            "Step {idx}: action='move_resize' requires x, y, width, or height."
                        ));
                    }
                    if let Some(w) = step.get("width")
                        && w.as_i64().is_none_or(|n| n <= 0)
                    {
                        return Err(format!("Step {idx}: invalid width."));
                    }
                    if let Some(h) = step.get("height")
                        && h.as_i64().is_none_or(|n| n <= 0)
                    {
                        return Err(format!("Step {idx}: invalid height."));
                    }
                }
                let target_desc = step_win
                    .as_ref()
                    .or(default_window.as_ref())
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("foreground");
                format!("{action}_window '{target_desc}'")
            }
            MacroOp::LaunchApp => {
                let app = step["app"]
                    .as_str()
                    .ok_or_else(|| format!("Step {idx}: launch_app requires 'app'."))?;
                target::validate_launch_request(app, step["args"].as_str())
                    .map_err(|e| format!("Step {idx}: {e}"))?;
                format!("launch_app '{app}'")
            }
            MacroOp::MarkClick => {
                let mark_id = validate_mark_id(step, idx)?;
                if step.get("x").is_some()
                    || step.get("y").is_some()
                    || step.get("target").is_some()
                {
                    return Err(format!(
                        "Step {idx}: mark_click accepts 'mark' without x/y/target."
                    ));
                }
                validate_button(step, idx, true)?;
                validate_modifiers(step, idx)?;
                let is_bg = validate_background_opt(step, idx)?;
                let _ = validate_hold_ms_opt(step, idx)?;
                if is_bg {
                    format!("mark_click [{mark_id}] (background)")
                } else {
                    format!("mark_click [{mark_id}]")
                }
            }
            MacroOp::Click => {
                validate_coord_space(step, idx)?;
                validate_button(step, idx, true)?;
                validate_modifiers(step, idx)?;
                let is_bg = validate_background_opt(step, idx)?;
                let _ = validate_hold_ms_opt(step, idx)?;
                let bg_suffix = if is_bg { " (background)" } else { "" };
                if step.get("mark").is_some() {
                    let mark_id = validate_mark_id(step, idx)?;
                    if step.get("x").is_some()
                        || step.get("y").is_some()
                        || step.get("target").is_some()
                    {
                        return Err(format!(
                            "Step {idx}: click cannot mix 'mark' with x/y/target."
                        ));
                    }
                    format!("mark_click [{mark_id}]{bg_suffix}")
                } else if let Some(tgt) = step["target"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if step.get("x").is_some() || step.get("y").is_some() {
                        return Err(format!(
                            "Step {idx}: click cannot mix 'target' with x/y coordinates."
                        ));
                    }
                    format!("click '{tgt}'{bg_suffix}")
                } else if step["current_position"] == true {
                    format!("click (current_position){bg_suffix}")
                } else {
                    validate_number_coord(step, "x", idx)?;
                    validate_number_coord(step, "y", idx)?;
                    format!("click ({}, {}){bg_suffix}", step["x"], step["y"])
                }
            }
            MacroOp::MoveMouse => {
                validate_coord_space(step, idx)?;
                let is_bg = validate_background_opt(step, idx)?;
                let bg_suffix = if is_bg { " (background)" } else { "" };
                if step.get("mark").is_some() {
                    let mark_id = validate_mark_id(step, idx)?;
                    if step.get("x").is_some() || step.get("y").is_some() {
                        return Err(format!(
                            "Step {idx}: move_mouse cannot mix 'mark' with x/y coordinates."
                        ));
                    }
                    format!("move_mouse [{mark_id}]{bg_suffix}")
                } else {
                    validate_number_coord(step, "x", idx)?;
                    validate_number_coord(step, "y", idx)?;
                    format!("move_mouse ({}, {}){bg_suffix}", step["x"], step["y"])
                }
            }
            MacroOp::UiAction => {
                let action = native::validate_ui_action_args(step)
                    .map_err(|e| format!("Step {idx}: {e}"))?;
                if step.get("mark").is_some() {
                    let _ = validate_mark_id(step, idx)?;
                }
                if action != "move_element" && (step.get("x").is_some() || step.get("y").is_some()) {
                    validate_number_coord(step, "x", idx)?;
                    validate_number_coord(step, "y", idx)?;
                }
                let allows_window_root = matches!(
                    action,
                    "focus" | "window_state" | "resize" | "move_element"
                );
                let has_selector = step.get("mark").is_some()
                    || step["name"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                    || step["automation_id"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                    || step["control_type"]
                        .as_str()
                        .or_else(|| step["role"].as_str())
                        .is_some_and(|s| !s.trim().is_empty())
                    || (action != "move_element"
                        && step.get("x").is_some()
                        && step.get("y").is_some())
                    || allows_window_root;
                if !has_selector {
                    return Err(format!(
                        "Step {idx}: ui_action requires mark, name, automation_id, control_type/role, or x/y."
                    ));
                }
                if let Some(m) = step.get("mark").and_then(Value::as_u64) {
                    format!("ui_action:{action} [{m}]")
                } else if let Some(n) = step["name"].as_str().filter(|s| !s.is_empty()) {
                    format!("ui_action:{action} '{n}'")
                } else {
                    format!("ui_action:{action}")
                }
            }
            MacroOp::TypeText => {
                let is_bg = validate_background_opt(step, idx)?;
                let text = step["text"]
                    .as_str()
                    .ok_or_else(|| format!("Step {idx}: type_text requires 'text'."))?;
                let count = text.chars().count();
                if count == 0 || count > MAX_TYPED_CHARS {
                    return Err(format!(
                        "Step {idx}: type_text expects 1 to {MAX_TYPED_CHARS} characters."
                    ));
                }
                if is_bg {
                    format!("type_text ({count} chars, background)")
                } else {
                    format!("type_text ({count} chars)")
                }
            }
            MacroOp::PressKeys => {
                let is_bg = validate_background_opt(step, idx)?;
                let _ = validate_hold_ms_opt(step, idx)?;
                let keys = step["keys"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("Step {idx}: press_keys requires 'keys'."))?;
                let chords: Vec<&str> = keys.split(',').collect();
                if chords.len() > 32 {
                    return Err(format!("Step {idx}: too many key chords (max 32)."));
                }
                for chord in chords {
                    if parse_combo(chord).is_none() {
                        return Err(format!("Step {idx}: unknown key in '{chord}'."));
                    }
                }
                if is_bg {
                    format!("press_keys '{keys}' (background)")
                } else {
                    format!("press_keys '{keys}'")
                }
            }
            MacroOp::Scroll => {
                validate_coord_space(step, idx)?;
                let amount = step["amount"]
                    .as_i64()
                    .ok_or_else(|| format!("Step {idx}: scroll requires integer 'amount'."))?;
                input::resolve_scroll_event(amount, step["direction"].as_str())
                    .map_err(|e| format!("Step {idx}: {e}"))?;
                if step.get("mark").is_some() {
                    let _ = validate_mark_id(step, idx)?;
                    if step.get("x").is_some() || step.get("y").is_some() {
                        return Err(format!(
                            "Step {idx}: scroll cannot mix 'mark' with x/y coordinates."
                        ));
                    }
                } else if step.get("x").is_some() || step.get("y").is_some() {
                    validate_number_coord(step, "x", idx)?;
                    validate_number_coord(step, "y", idx)?;
                }
                let dir = step["direction"].as_str().unwrap_or("vertical");
                format!("scroll {amount} ({dir})")
            }
            MacroOp::Drag => {
                validate_coord_space(step, idx)?;
                validate_button(step, idx, false)?;
                validate_modifiers(step, idx)?;
                validate_number_coord(step, "from_x", idx)?;
                validate_number_coord(step, "from_y", idx)?;
                validate_number_coord(step, "to_x", idx)?;
                validate_number_coord(step, "to_y", idx)?;
                format!(
                    "drag ({},{})->({},{})",
                    step["from_x"], step["from_y"], step["to_x"], step["to_y"]
                )
            }
            MacroOp::WaitSettle => {
                let ms = step["settle_ms"]
                    .as_u64()
                    .or_else(|| step["ms"].as_u64())
                    .unwrap_or(DEFAULT_SETTLE_MS)
                    .min(MAX_SETTLE_MS);
                format!("wait_settle ({ms}ms)")
            }
        };

        step_summaries.push(format!("{}. {summary}", idx + 1));
        validated.push(ValidatedStep {
            index: idx,
            op,
            raw: step.clone(),
            summary,
        });
    }

    let summary = format!(
        "{} step{}: {}",
        validated.len(),
        if validated.len() == 1 { "" } else { "s" },
        step_summaries.join(" -> ")
    );

    Ok(ValidatedMacro {
        steps: validated,
        summary,
        observe,
        annotate,
        max_marks,
        settle_ms,
        default_window,
    })
}

/// Computes `no_visible_change` from post-action diff telemetry.
pub fn is_no_visible_change(visual_diff_pct: f64, window_changed: bool) -> bool {
    visual_diff_pct < NO_CHANGE_DIFF_PCT_THRESHOLD && !window_changed
}

fn is_interrupt_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("interrupted") || lower.contains("taken over")
}

/// Core sequential macro runner parameterized over per-step execution and optional recovery/final
/// observation hooks so partial failures, takeover interrupts, and telemetry can be unit-tested
/// deterministically without sending OS input.
pub(crate) async fn run_macro_loop<F, Fut, ObsF, ObsFut>(
    steps: &[ValidatedStep],
    observe: bool,
    mut run_step: F,
    mut check_active: impl FnMut() -> Result<(), String>,
    mut run_observe: ObsF,
) -> Value
where
    F: FnMut(&ValidatedStep) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
    ObsF: FnMut(bool) -> ObsFut,
    ObsFut: Future<Output = Option<Value>>,
{
    let mut completed_steps: Vec<Value> = Vec::with_capacity(steps.len());

    for step in steps {
        if let Err(e) = check_active() {
            return json!({
                "success": false,
                "completed_steps": completed_steps,
                "completed_count": completed_steps.len(),
                "failed_step": step.index,
                "failed_op": step.op.as_str(),
                "interrupted": true,
                "error": e,
                "visual_diff_pct": 0.0f64,
                "window_changed": false,
                "no_visible_change": true,
            });
        }

        match run_step(step).await {
            Ok(step_out) => {
                let mut rec = json!({
                    "step": step.index,
                    "op": step.op.as_str(),
                    "ok": true,
                });
                for k in [
                    "delivery",
                    "action",
                    "mark",
                    "zero_hijack",
                    "background",
                    "foreground_changed",
                    "hold_ms",
                    "unsupported_framework",
                    "note",
                    "was_minimized",
                    "toggle_state",
                    "expand_collapse_state",
                    "window_visual_state",
                    "window_id",
                    "modal_dialog_opened",
                    "new_windows",
                    "window_closed",
                    "parent_window",
                    "x",
                    "y",
                    "launched_via",
                    "settled_ms",
                ] {
                    if let Some(v) = step_out.get(k) {
                        rec[k] = v.clone();
                    }
                }
                completed_steps.push(rec);
            }
            Err(err) => {
                let interrupted = check_active().is_err() || is_interrupt_error(&err);
                let mut out = json!({
                    "success": false,
                    "completed_steps": completed_steps,
                    "completed_count": completed_steps.len(),
                    "failed_step": step.index,
                    "failed_op": step.op.as_str(),
                    "interrupted": interrupted,
                    "error": err,
                });
                if observe && !interrupted {
                    if let Some(rec_obs) = run_observe(true).await
                        && let Some(obj) = rec_obs.as_object()
                    {
                        for (k, v) in obj {
                            if k != "success" && k != "error" {
                                out[k] = v.clone();
                            }
                        }
                    }
                }
                if out.get("visual_diff_pct").is_none() {
                    out["visual_diff_pct"] = json!(0.0f64);
                }
                if out.get("window_changed").is_none() {
                    out["window_changed"] = json!(false);
                }
                let diff = out["visual_diff_pct"].as_f64().unwrap_or(0.0);
                let wchg = out["window_changed"].as_bool().unwrap_or(false);
                out["no_visible_change"] = json!(is_no_visible_change(diff, wchg));
                return out;
            }
        }
    }

    let mut out = json!({
        "success": true,
        "completed_steps": completed_steps,
        "completed_count": completed_steps.len(),
    });
    if observe {
        if let Some(obs) = run_observe(false).await
            && let Some(obj) = obs.as_object()
        {
            for (k, v) in obj {
                if k != "success" {
                    out[k] = v.clone();
                }
            }
        }
    }
    if out.get("visual_diff_pct").is_none() {
        out["visual_diff_pct"] = json!(0.0f64);
    }
    if out.get("window_changed").is_none() {
        out["window_changed"] = json!(false);
    }
    let diff = out["visual_diff_pct"].as_f64().unwrap_or(0.0);
    let wchg = out["window_changed"].as_bool().unwrap_or(false);
    out["no_visible_change"] = json!(is_no_visible_change(diff, wchg));
    out
}

fn apply_default_window(step_args: &mut Value, default_window: &Option<(String, String)>) {
    let has_own = step_args.get("window_id").is_some()
        || step_args.get("window_title").is_some()
        || step_args.get("process_name").is_some();
    if !has_own
        && let Some((k, v)) = default_window
        && let Some(obj) = step_args.as_object_mut()
    {
        obj.insert(k.clone(), json!(v));
    }
}

pub struct DesktopActTool;

impl Tool for DesktopActTool {
    fn id(&self) -> &'static str {
        "desktop_act"
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }

    fn schema(&self) -> ToolSchema {
        let mut step_props = serde_json::Map::new();
        step_props.insert(
            "op".into(),
            json!({
                "type": "string",
                "enum": [
                    "focus_window",
                    "launch_app",
                    "click",
                    "mark_click",
                    "move_mouse",
                    "ui_action",
                    "type_text",
                    "press_keys",
                    "scroll",
                    "drag",
                    "wait_settle"
                ]
            }),
        );
        for (k, v) in [
            ("window_id", json!({ "type": "string" })),
            ("window_title", json!({ "type": "string" })),
            ("process_name", json!({ "type": "string" })),
            ("frame_id", json!({ "type": "string" })),
            ("mark", json!({ "type": "integer", "minimum": 1 })),
            ("prefer_uia", json!({ "type": "boolean" })),
            ("app", json!({ "type": "string" })),
            ("args", json!({ "type": "string" })),
            ("focus_if_running", json!({ "type": "boolean" })),
            ("wait_ms", json!({ "type": "integer", "minimum": 0, "maximum": 8000 })),
            ("action", json!({ "type": "string", "description": "Window (focus/restore/show_background/minimize/maximize/move_resize/snap/close) or UIA action (invoke/toggle/expand/collapse/set_value/get_value/select/focus/scroll_into_view/window_state/resize/move_element)" })),
            ("snap", json!({ "type": "string" })),
            ("monitor_index", json!({ "type": "integer", "minimum": 0 })),
            ("target", json!({ "type": "string" })),
            ("role", json!({ "type": "string" })),
            ("control_type", json!({ "type": "string" })),
            ("name", json!({ "type": "string" })),
            ("automation_id", json!({ "type": "string" })),
            ("index", json!({ "type": "integer", "minimum": 0 })),
            ("value", json!({ "type": "string", "description": "For ui_action set_value or window_state" })),
            ("expect_text", json!({ "type": "string" })),
            ("x", json!({ "type": "number" })),
            ("y", json!({ "type": "number" })),
            ("from_x", json!({ "type": "number" })),
            ("from_y", json!({ "type": "number" })),
            ("to_x", json!({ "type": "number" })),
            ("to_y", json!({ "type": "number" })),
            ("width", json!({ "type": "number", "minimum": 1 })),
            ("height", json!({ "type": "number", "minimum": 1 })),
            ("move_x", json!({ "type": "number" })),
            ("move_y", json!({ "type": "number" })),
            ("coord_space", json!({ "type": "string", "enum": ["screen", "screenshot", "normalized"] })),
            ("button", json!({ "type": "string", "enum": ["left", "right", "middle"] })),
            ("double", json!({ "type": "boolean" })),
            ("clicks", json!({ "type": "integer", "minimum": 1, "maximum": 3 })),
            ("modifiers", json!({ "type": "string" })),
            ("current_position", json!({ "type": "boolean" })),
            ("reveal", json!({ "type": "boolean" })),
            ("background", json!({ "type": "boolean", "description": "PostMessage input without focus steal" })),
            ("text", json!({ "type": "string" })),
            ("keys", json!({ "type": "string" })),
            ("hold_ms", json!({ "type": "integer", "minimum": 0, "maximum": 5000 })),
            ("amount", json!({ "type": "integer" })),
            ("direction", json!({ "type": "string", "enum": ["up", "down", "left", "right"] })),
            ("settle_ms", json!({ "type": "integer", "minimum": 0, "maximum": 3000 })),
            ("ms", json!({ "type": "integer", "minimum": 0, "maximum": 3000 })),
        ] {
            step_props.insert(k.into(), v);
        }

        ToolSchema {
            name: self.id().into(),
            description: "Run 1..=12 desktop GUI steps under one approval gate (supports mark_click with UIA auto-promotion, background=true PostMessage, show_background, UIA actions, hold_ms) and return a settled Set-of-Mark observation.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 12,
                        "items": {
                            "type": "object",
                            "properties": Value::Object(step_props),
                            "required": ["op"]
                        }
                    },
                    "window_id": { "type": "string" },
                    "window_title": { "type": "string" },
                    "process_name": { "type": "string" },
                    "frame_id": { "type": "string" },
                    "observe": { "type": "boolean", "description": "Post-macro observe (default true)" },
                    "annotate": { "type": "boolean", "description": "SoM badges on observe (default true)" },
                    "max_marks": { "type": "integer", "minimum": 1, "maximum": 80 },
                    "settle_ms": { "type": "integer", "minimum": 0, "maximum": 3000 },
                    "intent_id": { "type": "string" }
                },
                "required": ["steps"]
            }),
        }
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            execute_desktop_act(args, ctx)
                .await
                .unwrap_or_else(desktop_error_json)
        })
    }
}

async fn execute_desktop_act(args: Value, ctx: &ToolContext) -> Result<Value, String> {
    // 1. Validate EVERY step upfront BEFORE requesting approval or mutating anything!
    let validated = validate_macro_args(&args)?;

    // Pre-check current frame validity for mark_click / screenshot / normalized steps before confirmation.
    let initial_sig = capture::stamp();
    let initial_frame = Frame::latest("desktop", &initial_sig).ok();
    for step in &validated.steps {
        let needs_mark_now = matches!(step.op, MacroOp::MarkClick)
            || (matches!(
                step.op,
                MacroOp::Click | MacroOp::MoveMouse | MacroOp::UiAction | MacroOp::Scroll
            ) && step.raw.get("mark").is_some());
        // If step 0 requires a mark (before any launch/focus/wait_settle), pre-verify it exists.
        if needs_mark_now && step.index == 0 {
            let mark_id = step.raw["mark"].as_u64().unwrap_or(0) as u32;
            let f = initial_frame.as_ref().ok_or(
                "Step 0 uses a Set-of-Mark id, but no active frame exists. Run desktop_observe first.",
            )?;
            if f.resolve_mark(mark_id).is_none() {
                return Err(format!(
                    "Step 0: unknown mark [{mark_id}] on current frame ({} marks available). Run desktop_observe to refresh marks.",
                    f.marks_len()
                ));
            }
        }
    }

    // 2. ONE single approval gate summarizing the entire sequence!
    if !confirm_desktop(ctx, "desktop_act", &validated.summary).await {
        return Err("Desktop action declined".into());
    }
    control::claim("desktop", initial_frame.as_ref(), &format!("desktop_act:{}", validated.summary))?;

    // 3. Arm 60fps Agent Cursor + WH_MOUSE_LL/WH_KEYBOARD_LL user-takeover hook for foreground
    //    macros; pure background macros (all steps `background: true` / `show_background`) stay
    //    non-disruptive so normal user mouse/keyboard use in other windows does not abort them.
    let is_pure_background_macro = validated.steps.iter().all(|s| match s.op {
        MacroOp::Click
        | MacroOp::MarkClick
        | MacroOp::MoveMouse
        | MacroOp::TypeText
        | MacroOp::PressKeys => s.raw["background"] == true,
        MacroOp::FocusWindow => {
            let act = s.raw["action"]
                .as_str()
                .unwrap_or("focus")
                .trim()
                .to_ascii_lowercase();
            matches!(act.as_str(), "show_background" | "restore_background")
        }
        _ => false,
    });
    let _control_active = (!is_pure_background_macro).then(ControlActiveGuard::arm);
    let _input_activity = (!is_pure_background_macro).then(crate::activity::input);

    // 4. Snapshot pre-action foreground state, target PID windows, and baseline thumbnail.
    let before_fg_hwnd = unsafe { GetForegroundWindow().0 as usize };
    let before_fg_title = read_active_window()["title"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let (before_target_hwnd_u64, before_target_pid) = {
        let resolved_win = validated
            .default_window
            .as_ref()
            .and_then(|(k, v)| target::select_any(&json!({ k: v }), ctx).ok())
            .or_else(|| initial_frame.as_ref().and_then(|f| f.window.as_ref().map(|(w, _)| w.clone())));
        if let Some(w) = resolved_win {
            (w.hwnd_u64(), w.pid)
        } else {
            let fg_hwnd = windows::Win32::Foundation::HWND(before_fg_hwnd as *mut _);
            (before_fg_hwnd as u64, target::pid_for_hwnd(fg_hwnd))
        }
    };
    let before_pid_wins = if before_target_pid != 0 {
        target::snapshot_pid_windows(before_target_pid)
    } else {
        Vec::new()
    };
    let baseline_thumb = initial_frame
        .as_ref()
        .and_then(|f| f.thumb().cloned())
        .or_else(|| {
            Frame::for_crop("desktop", &initial_sig)
                .ok()
                .and_then(|f| f.thumb().cloned())
        });

    let active_window_selector = std::sync::Mutex::new(validated.default_window.clone());
    let macro_frame = std::sync::Mutex::new(initial_frame);
    let switched_window = std::sync::atomic::AtomicBool::new(false);

    let out = run_macro_loop(
        &validated.steps,
        validated.observe,
        |step| {
            let step_clone = step.clone();
            let active_win_ref = &active_window_selector;
            let frame_ref = &macro_frame;
            let switched_ref = &switched_window;
            async move {
                control::check()?;
                let mut step_args = step_clone.raw.clone();
                if let Some(obj) = step_args.as_object_mut() {
                    obj.remove("op");
                    // Post-macro observe runs once at the end; individual steps stay fast.
                    obj.insert("observe".into(), json!(false));
                }

                let cur_default_win = active_win_ref.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let cur_frame = frame_ref.lock().unwrap_or_else(|e| e.into_inner()).clone();

                // Elevated windows are routed seamlessly through the persistent Elevated Desktop
                // Broker by each step handler (`manage_window_confirmed`, `execute_mark_click`,
                // `desktop_input`, `native_action`).

                match step_clone.op {
                    MacroOp::FocusWindow => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        if step_args.get("action").is_none() {
                            step_args["action"] = json!("focus");
                        }
                        let is_bg_show = step_args["action"]
                            .as_str()
                            .is_some_and(|a| {
                                matches!(
                                    a.trim().to_ascii_lowercase().as_str(),
                                    "show_background" | "restore_background"
                                )
                            });
                        let res = target::manage_window_confirmed(step_args, ctx, false).await?;
                        if let Some(wid) = res["window_id"].as_str() {
                            *active_win_ref.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(("window_id".into(), wid.to_string()));
                            *frame_ref.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            if !is_bg_show {
                                switched_ref.store(true, std::sync::atomic::Ordering::Release);
                            }
                        }
                        Ok(res)
                    }
                    MacroOp::LaunchApp => {
                        let res = target::launch_app_confirmed(step_args, ctx, false).await?;
                        if let Some(wid) = res["window_id"].as_str() {
                            *active_win_ref.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(("window_id".into(), wid.to_string()));
                            *frame_ref.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            switched_ref.store(true, std::sync::atomic::Ordering::Release);
                        }
                        Ok(res)
                    }
                    MacroOp::MarkClick => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        let out =
                            execute_mark_click(step_args, ctx, false, false, true, cur_frame)
                                .await?;
                        check_background_step_outcome(out)
                    }
                    MacroOp::Click => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        if step_args.get("mark").is_some() {
                            let out =
                                execute_mark_click(step_args, ctx, false, false, true, cur_frame)
                                    .await?;
                            check_background_step_outcome(out)
                        } else {
                            let has_win = step_args.get("window_id").is_some()
                                || step_args.get("window_title").is_some()
                                || step_args.get("process_name").is_some();
                            let is_bg = step_args["background"] == true;
                            let bound = if has_win {
                                let reveal = step_args["reveal"].as_bool().unwrap_or(!is_bg);
                                Some(if is_bg || reveal {
                                    target::select_any(&step_args, ctx)?
                                } else {
                                    target::select(&step_args, ctx)?
                                })
                            } else {
                                None
                            };
                            if step_args.get("target").is_some()
                                && let Some(w) = &bound
                                && w.is_visible_and_restored()
                            {
                                let (x, y) = target::refresh_point(w, &step_args).await?;
                                step_args["x"] = json!(x);
                                step_args["y"] = json!(y);
                            }
                            let opts = input::InputOptions::macro_step(None, cur_frame);
                            let mut out = input::run_bound_with_options(
                                "desktop_click",
                                step_args.clone(),
                                ctx,
                                bound.as_ref(),
                                opts,
                            )
                            .await?;
                            out = check_background_step_outcome(out)?;
                            if let Some(w) = &bound {
                                out["window_id"] = json!(w.id);
                                if let Some(txt) = step_args["expect_text"]
                                    .as_str()
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    let wait = step_args["timeout_ms"]
                                        .as_u64()
                                        .unwrap_or(1200)
                                        .min(10000);
                                    target::verify(&mut out, w, txt, wait).await;
                                    if out["success"] == false {
                                        return Err(out["error"]
                                            .as_str()
                                            .unwrap_or("Expected text unconfirmed")
                                            .to_string());
                                    }
                                }
                            }
                            Ok(out)
                        }
                    }
                    MacroOp::MoveMouse => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        let bound = resolve_optional_window(&step_args, ctx)?;
                        let opts = input::InputOptions::macro_step(None, cur_frame);
                        let out = input::run_bound_with_options(
                            "desktop_move_mouse",
                            step_args,
                            ctx,
                            bound.as_ref(),
                            opts,
                        )
                        .await?;
                        check_background_step_outcome(out)
                    }
                    MacroOp::UiAction => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        native::run_with_options(step_args, ctx, false, false, cur_frame)
                            .await
                            .map_err(|v| {
                                v["error"]
                                    .as_str()
                                    .unwrap_or("UI action failed")
                                    .to_string()
                            })
                    }
                    MacroOp::TypeText => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        let bound = resolve_optional_window(&step_args, ctx)?;
                        let opts = input::InputOptions::macro_step(None, None);
                        let out = input::run_bound_with_options(
                            "desktop_type_text",
                            step_args,
                            ctx,
                            bound.as_ref(),
                            opts,
                        )
                        .await?;
                        check_background_step_outcome(out)
                    }
                    MacroOp::PressKeys => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        let bound = resolve_optional_window(&step_args, ctx)?;
                        let opts = input::InputOptions::macro_step(None, None);
                        let out = input::run_bound_with_options(
                            "desktop_press_keys",
                            step_args,
                            ctx,
                            bound.as_ref(),
                            opts,
                        )
                        .await?;
                        check_background_step_outcome(out)
                    }
                    MacroOp::Scroll => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        let bound = resolve_optional_window(&step_args, ctx)?;
                        let opts = input::InputOptions::macro_step(None, cur_frame);
                        input::run_bound_with_options(
                            "desktop_scroll",
                            step_args,
                            ctx,
                            bound.as_ref(),
                            opts,
                        )
                        .await
                    }
                    MacroOp::Drag => {
                        apply_default_window(&mut step_args, &cur_default_win);
                        let bound = resolve_optional_window(&step_args, ctx)?;
                        let opts = input::InputOptions::macro_step(None, cur_frame);
                        input::run_bound_with_options(
                            "desktop_drag",
                            step_args,
                            ctx,
                            bound.as_ref(),
                            opts,
                        )
                        .await
                    }
                    MacroOp::WaitSettle => {
                        let step_settle_ms = step_args["settle_ms"]
                            .as_u64()
                            .or_else(|| step_args["ms"].as_u64())
                            .unwrap_or(DEFAULT_SETTLE_MS)
                            .min(MAX_SETTLE_MS);
                        let wait_change = step_args["wait_for_change_ms"]
                            .as_u64()
                            .unwrap_or(200)
                            .min(MAX_SETTLE_MS);
                        if ctx.settings.is_tool_enabled("desktop_screenshot", true) {
                            let mut settle_args = json!({ "fresh": true });
                            apply_default_window(&mut settle_args, &cur_default_win);
                            if let Some(p) = settle_args["process_name"].as_str() {
                                let probe = json!({ "process_name": p });
                                if let Ok(w) = target::select(&probe, ctx) {
                                    settle_args.as_object_mut().unwrap().remove("process_name");
                                    settle_args["window_id"] = json!(w.id);
                                }
                            }
                            let res = capture::wait_for_surface_settle(
                                &settle_args,
                                ctx,
                                None,
                                wait_change,
                                step_settle_ms,
                            )
                            .await?;
                            if let Ok(fresh) = Frame::latest("desktop", &capture::stamp()) {
                                *frame_ref.lock().unwrap_or_else(|e| e.into_inner()) = Some(fresh);
                            }
                            Ok(res)
                        } else {
                            let mut left = step_settle_ms;
                            while left > 0 {
                                let chunk = left.min(25);
                                tokio::time::sleep(Duration::from_millis(chunk)).await;
                                control::check()?;
                                left -= chunk;
                            }
                            Ok(json!({ "success": true, "settled_ms": step_settle_ms }))
                        }
                    }
                }
            }
        },
        control::check,
        |is_recovery| {
            let active_win_ref = &active_window_selector;
            let switched_ref = &switched_window;
            let baseline = baseline_thumb.clone();
            let before_title = before_fg_title.clone();
            async move {
                let after_fg_hwnd = unsafe { GetForegroundWindow().0 as usize };
                let after_fg_title = read_active_window()["title"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let win_changed = after_fg_hwnd != before_fg_hwnd
                    || after_fg_title != before_title
                    || switched_ref.load(std::sync::atomic::Ordering::Acquire);

                if !ctx.settings.is_tool_enabled("desktop_screenshot", true) {
                    return Some(json!({
                        "window_changed": win_changed,
                        "visual_diff_pct": 0.0f64,
                        "active_window": read_active_window_for(ctx),
                    }));
                }

                let mut obs_args = json!({
                    "annotate": validated.annotate,
                    "max_marks": validated.max_marks,
                    "settle": true,
                    "settle_ms": if is_recovery { validated.settle_ms.min(250) } else { validated.settle_ms },
                    "fresh": true,
                });
                let cur_win = active_win_ref.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some((k, v)) = &cur_win {
                    // Only scope observation to the window if it is still visible & restored;
                    // otherwise fall back to full monitor capture cleanly.
                    let probe = json!({ k: v });
                    if target::select(&probe, ctx).is_ok() {
                        obs_args[k] = json!(v);
                    }
                }

                let effective_baseline = if win_changed { None } else { baseline };
                match crate::som::observe(obs_args, ctx, effective_baseline).await {
                    Ok(mut obs) => {
                        obs["window_changed"] = json!(win_changed);
                        Some(obs)
                    }
                    Err(e) => Some(json!({
                        "observation_error": e,
                        "window_changed": win_changed,
                        "visual_diff_pct": 0.0f64,
                        "active_window": read_active_window_for(ctx),
                    })),
                }
            }
        },
    )
    .await;

    // Ensure non-observe path still reports accurate window_changed / no_visible_change / active_window,
    // and attach any newly opened dialogs/popups or target window closure for the target PID.
    let mut final_out = out;
    if !validated.observe {
        if before_target_pid != 0 {
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
        let after_fg_hwnd = unsafe { GetForegroundWindow().0 as usize };
        let after_fg_title = read_active_window()["title"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let win_changed = after_fg_hwnd != before_fg_hwnd
            || after_fg_title != before_fg_title
            || switched_window.load(std::sync::atomic::Ordering::Acquire);
        final_out["window_changed"] = json!(win_changed);
        final_out["no_visible_change"] = json!(is_no_visible_change(
            final_out["visual_diff_pct"].as_f64().unwrap_or(0.0),
            win_changed
        ));
        final_out["active_window"] = read_active_window_for(ctx);
    }

    if before_target_pid != 0 {
        let after_pid_wins = target::snapshot_pid_windows(before_target_pid);
        let pid_diff =
            target::diff_pid_windows(&before_pid_wins, &after_pid_wins, before_target_hwnd_u64);
        target::attach_pid_window_diff(&mut final_out, &pid_diff, ctx);
        if !pid_diff.new_windows.is_empty() || pid_diff.target_closed {
            final_out["window_changed"] = json!(true);
            final_out["no_visible_change"] = json!(false);
        }
    }

    Ok(final_out)
}

fn check_background_step_outcome(out: Value) -> Result<Value, String> {
    if out["background"] == true && out["success"] == false {
        let fw = out["unsupported_framework"]
            .as_str()
            .unwrap_or("unsupported_background_target");
        let note = out["note"]
            .as_str()
            .unwrap_or("Background PostMessage input was not supported for this window; escalate to UIA or foreground/system input.");
        return Err(format!("unsupported_framework={fw}: {note}"));
    }
    Ok(out)
}

fn resolve_optional_window(
    step_args: &Value,
    ctx: &ToolContext,
) -> Result<Option<target::Window>, String> {
    let has_win = step_args.get("window_id").is_some()
        || step_args.get("window_title").is_some()
        || step_args.get("process_name").is_some();
    if !has_win {
        return Ok(None);
    }
    let is_bg = step_args["background"] == true;
    let reveal = step_args["reveal"].as_bool().unwrap_or(!is_bg);
    let win = if is_bg || reveal {
        target::select_any(step_args, ctx)?
    } else {
        target::select(step_args, ctx)?
    };
    Ok(Some(win))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn validates_all_macro_ops_bounds_and_rejects_bad_steps_upfront() {
        // Empty steps & >12 steps rejected.
        assert!(validate_macro_args(&json!({"steps": []})).is_err());
        let too_many: Vec<Value> = (0..13)
            .map(|_| json!({"op": "wait_settle", "ms": 50}))
            .collect();
        assert!(validate_macro_args(&json!({"steps": too_many})).is_err());

        // Unknown op rejected.
        assert!(
            validate_macro_args(&json!({"steps": [{"op": "teleport"}]})).is_err()
        );

        // Bad key combo rejected upfront (before confirmation).
        assert!(
            validate_macro_args(&json!({"steps": [{"op": "press_keys", "keys": "F25"}]})).is_err()
        );

        // Shell injection in launch_app rejected upfront.
        assert!(
            validate_macro_args(
                &json!({"steps": [{"op": "launch_app", "app": "notepad.exe & whoami"}]})
            )
            .is_err()
        );

        // mark_click requires mark >= 1 and rejects mixing x/y.
        assert!(validate_macro_args(&json!({"steps": [{"op": "mark_click"}]})).is_err());
        assert!(
            validate_macro_args(&json!({"steps": [{"op": "mark_click", "mark": 0}]})).is_err()
        );
        assert!(
            validate_macro_args(
                &json!({"steps": [{"op": "mark_click", "mark": 2, "x": 10, "y": 20}]})
            )
            .is_err()
        );

        // Invalid coord_space rejected.
        assert!(
            validate_macro_args(
                &json!({"steps": [{"op": "click", "x": 500, "y": 500, "coord_space": "invalid"}]})
            )
            .is_err()
        );

        // Valid multi-step macro passes and builds clean summary without leaking typed text.
        let valid = validate_macro_args(&json!({
            "window_title": "Task Manager",
            "settle_ms": 9000,
            "steps": [
                {"op": "focus_window"},
                {"op": "mark_click", "mark": 14},
                {"op": "type_text", "text": "supersecret123"},
                {"op": "press_keys", "keys": "ctrl+s, enter"},
                {"op": "scroll", "amount": 3, "direction": "down"},
                {"op": "click", "x": 500, "y": 500, "coord_space": "normalized"},
                {"op": "drag", "from_x": 100, "from_y": 100, "to_x": 400, "to_y": 400, "coord_space": "normalized"},
                {"op": "ui_action", "action": "invoke", "mark": 5},
                {"op": "wait_settle", "settle_ms": 300}
            ]
        }))
        .unwrap();
        assert_eq!(valid.steps.len(), 9);
        assert_eq!(valid.settle_ms, MAX_SETTLE_MS);
        assert!(valid.observe);
        assert!(valid.annotate);
        assert!(valid.summary.contains("9 steps:"));
        assert!(valid.summary.contains("mark_click [14]"));
        assert!(valid.summary.contains("type_text (14 chars)"));
        assert!(!valid.summary.contains("supersecret123"));
    }

    #[tokio::test]
    async fn partial_failure_stops_immediately_and_runs_recovery_observation() {
        let m = validate_macro_args(&json!({
            "steps": [
                {"op": "wait_settle", "ms": 10},
                {"op": "mark_click", "mark": 7},
                {"op": "press_keys", "keys": "enter"}
            ]
        }))
        .unwrap();

        let executed = Arc::new(AtomicUsize::new(0));
        let recovery_called = Arc::new(AtomicUsize::new(0));

        let ex = executed.clone();
        let rec = recovery_called.clone();
        let out = run_macro_loop(
            &m.steps,
            true,
            |step| {
                let ex = ex.clone();
                let idx = step.index;
                async move {
                    ex.fetch_add(1, Ordering::SeqCst);
                    if idx == 0 {
                        Ok(json!({"delivery": "settled", "settled_ms": 12}))
                    } else if idx == 1 {
                        Err("Mark [7] target disappeared".into())
                    } else {
                        panic!("step 2 must never execute after step 1 failed");
                    }
                }
            },
            || Ok(()),
            |is_recovery| {
                let rec = rec.clone();
                async move {
                    assert!(is_recovery, "failed macro must request recovery observation");
                    rec.fetch_add(1, Ordering::SeqCst);
                    Some(json!({
                        "frame_id": "recovery-frame-1",
                        "marks_legend": "[1] Button \"Retry\"",
                        "mark_count": 1,
                        "visual_diff_pct": 0.02,
                        "window_changed": false,
                    }))
                }
            },
        )
        .await;

        assert_eq!(out["success"], false);
        assert_eq!(executed.load(Ordering::SeqCst), 2);
        assert_eq!(recovery_called.load(Ordering::SeqCst), 1);
        assert_eq!(out["completed_count"], 1);
        assert_eq!(out["failed_step"], 1);
        assert_eq!(out["failed_op"], "mark_click");
        assert_eq!(out["interrupted"], false);
        assert_eq!(out["frame_id"], "recovery-frame-1");
        assert_eq!(out["no_visible_change"], true);
    }

    #[tokio::test]
    async fn user_takeover_interrupt_aborts_before_next_step_and_skips_recovery_obs() {
        let m = validate_macro_args(&json!({
            "steps": [
                {"op": "wait_settle", "ms": 10},
                {"op": "press_keys", "keys": "enter"}
            ]
        }))
        .unwrap();

        let checks = Arc::new(AtomicUsize::new(0));
        let obs_calls = Arc::new(AtomicUsize::new(0));
        let c = checks.clone();
        let o = obs_calls.clone();

        let out = run_macro_loop(
            &m.steps,
            true,
            |_| async { Ok(json!({"delivery": "ok"})) },
            move || {
                if c.fetch_add(1, Ordering::SeqCst) >= 1 {
                    Err("Control interrupted. Observe again before resuming.".into())
                } else {
                    Ok(())
                }
            },
            |_| {
                let o = o.clone();
                async move {
                    o.fetch_add(1, Ordering::SeqCst);
                    Some(json!({}))
                }
            },
        )
        .await;

        assert_eq!(out["success"], false);
        assert_eq!(out["interrupted"], true);
        assert_eq!(out["completed_count"], 1);
        assert_eq!(out["failed_step"], 1);
        assert_eq!(
            obs_calls.load(Ordering::SeqCst),
            0,
            "user takeover interrupt must not run recovery observation"
        );
    }

    #[test]
    fn no_visible_change_detection_matches_threshold_and_window_change() {
        assert!(is_no_visible_change(0.0, false));
        assert!(is_no_visible_change(0.049, false));
        assert!(!is_no_visible_change(0.05, false));
        assert!(!is_no_visible_change(12.5, false));
        assert!(!is_no_visible_change(0.0, true));
    }

    #[tokio::test]
    async fn invalid_macro_fails_before_touching_confirmation_gate() {
        let settings = gestu_storage::settings::AppSettings::new(Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        let gates = Arc::new(crate::gates::ConsentGates::new(settings.clone(), None));
        let ws = std::env::temp_dir();
        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some("conv-act".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(gestu_storage::MemoryStore::new(settings.clone())),
            task_store: Arc::new(gestu_storage::TaskStore::new(settings.clone())),
            commitment_store: Arc::new(gestu_storage::CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(gestu_storage::TrustLedgerStore::new(settings)),
            gates: Some(gates.clone()),
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });

        let res = DesktopActTool
            .execute(json!({"steps": [{"op": "press_keys", "keys": "F25"}]}), &ctx)
            .await;
        assert_eq!(res["success"], false);
        assert!(
            gates.action.current_pending().is_none(),
            "upfront validation must reject invalid steps before requesting confirmation"
        );
    }

    #[tokio::test]
    async fn multi_step_macro_uses_single_approval_gate_and_disarms_control_guard() {
        let settings = gestu_storage::settings::AppSettings::new(Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        // Disable desktop_screenshot so wait_settle uses the pure async sleep branch without display I/O.
        settings.set_tool_enabled("desktop_screenshot", false);
        let gates = Arc::new(crate::gates::ConsentGates::new(settings.clone(), None));
        let ws = std::env::temp_dir();
        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some("conv-act-gate".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(gestu_storage::MemoryStore::new(settings.clone())),
            task_store: Arc::new(gestu_storage::TaskStore::new(settings.clone())),
            commitment_store: Arc::new(gestu_storage::CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(gestu_storage::TrustLedgerStore::new(settings)),
            gates: Some(gates.clone()),
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });

        let args = json!({
            "observe": false,
            "steps": [
                {"op": "wait_settle", "ms": 10},
                {"op": "wait_settle", "ms": 10}
            ]
        });
        let ctx_run = ctx.clone();
        let args_run = args.clone();
        let handle = tokio::spawn(async move {
            control::scope(&ctx_run, &args_run, DesktopActTool.execute(args_run.clone(), &ctx_run))
                .await
        });

        // Wait for the single macro confirmation prompt.
        let mut req = None;
        for _ in 0..40 {
            if let Some(p) = gates.action.current_pending() {
                req = Some(p);
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let pending = req.expect("expected single confirmation prompt for desktop_act");
        assert!(
            pending.target_name.contains("2 steps:"),
            "target_name={}",
            pending.target_name
        );
        assert!(gates.action.respond(pending.id, true));

        let out = handle.await.unwrap();
        assert_eq!(out["success"], true, "{out}");
        assert_eq!(out["completed_count"], 2);
        assert_eq!(gates.action.pending_count(), 0);
        assert!(
            !crate::activity::takeover_enabled(),
            "ControlActiveGuard must disarm takeover hooks after macro finishes"
        );
    }

    #[test]
    fn desktop_act_supports_background_hold_ms_show_background_and_expanded_uia_steps() {
        let valid = validate_macro_args(&json!({
            "window_title": "Notepad",
            "steps": [
                {"op": "focus_window", "action": "show_background"},
                {"op": "move_mouse", "x": 200, "y": 300, "background": true},
                {"op": "click", "x": 200, "y": 300, "hold_ms": 650, "background": true},
                {"op": "type_text", "text": "hello bg", "background": true},
                {"op": "press_keys", "keys": "enter", "background": true},
                {"op": "ui_action", "action": "toggle", "name": "Word Wrap"},
                {"op": "ui_action", "action": "expand", "name": "File"},
                {"op": "ui_action", "action": "collapse", "name": "File"},
                {"op": "ui_action", "action": "scroll_into_view", "name": "Item 50"},
                {"op": "ui_action", "action": "window_state", "value": "normal"},
                {"op": "ui_action", "action": "resize", "width": 900.0, "height": 640.0},
                {"op": "ui_action", "action": "move_element", "move_x": 120.0, "move_y": 80.0}
            ]
        }))
        .expect("all Wave 2 CUA macro steps must validate cleanly");
        assert_eq!(valid.steps.len(), 12);
        assert!(valid.summary.contains("show_background_window"));
        assert!(valid.summary.contains("move_mouse (200, 300) (background)"));
        assert!(valid.summary.contains("click (200, 300) (background)"));
        assert!(valid.summary.contains("ui_action:window_state"));
        assert!(valid.summary.contains("ui_action:resize"));
        assert!(valid.summary.contains("ui_action:move_element"));

        // Alias `op: "move"` maps cleanly to MoveMouse.
        let alias = validate_macro_args(&json!({
            "steps": [{"op": "move", "x": 10, "y": 20, "background": true}]
        }))
        .expect("op='move' alias should parse");
        assert_eq!(alias.steps[0].op, MacroOp::MoveMouse);

        // Reject non-boolean background and missing resize/window_state params upfront.
        assert!(
            validate_macro_args(&json!({
                "steps": [{"op": "click", "x": 10, "y": 20, "background": "yes"}]
            }))
            .is_err()
        );
        assert!(
            validate_macro_args(&json!({
                "steps": [{"op": "ui_action", "action": "window_state", "value": "invalid"}]
            }))
            .is_err()
        );
        assert!(
            validate_macro_args(&json!({
                "steps": [{"op": "ui_action", "action": "resize", "width": 800}]
            }))
            .is_err()
        );

        // Verify schema exposes all new step properties.
        let schema = DesktopActTool.schema();
        let step_props = &schema.parameters["properties"]["steps"]["items"]["properties"];
        assert!(step_props["background"].is_object());
        assert_eq!(step_props["hold_ms"]["maximum"], json!(5000));
        assert!(step_props["move_x"].is_object());
        assert!(step_props["move_y"].is_object());
        assert!(step_props["clicks"].is_object());
        let ops = step_props["op"]["enum"].as_array().unwrap();
        assert!(ops.iter().any(|v| v == "move_mouse"));
    }
}
