//! Reacquire and execute native UI Automation actions (including off-screen scrolling,
//! flexible matching with ambiguity candidates, LegacyIAccessible fallback, window reveal,
//! expanded UIA patterns, graceful unreadable-child tree walking, and structured `show_diff`).
use super::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::POINT,
    System::Ole::{
        SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetElemsize,
        SafeArrayGetLBound, SafeArrayGetUBound,
    },
    UI::{Accessibility::*, WindowsAndMessaging::GetWindowThreadProcessId},
};

pub const UIA_DIFF_CACHE_MAX_HWNDS: usize = 16;
pub const UIA_DIFF_MAX_CHANGES: usize = 50;
pub const UIA_BOUNDS_ROUND_STEP: i32 = 4;

const UIA_MODAL_DETECT_MIN_MS: u64 = 350;
const UIA_POLL_INTERVAL_MS: u64 = 60;
const UIA_ACTION_STALL_TIMEOUT_MS: u64 = 2200;

#[derive(Clone, Debug)]
struct ResolvedElementInfo {
    rect_ltrb: [i32; 4],
    control_type: String,
    name: String,
}

/// Extended request struct for programmatic UI Automation action execution,
/// supporting `width`/`height` (for `resize`) and `move_x`/`move_y` (for `move_element`)
/// alongside `value` (for `set_value` and `window_state`).
#[derive(Clone, Debug, Default)]
pub struct UiActionRequest {
    pub action: String,
    pub window_id: Option<String>,
    pub window_title: Option<String>,
    pub process_name: Option<String>,
    pub frame_id: Option<String>,
    pub mark: Option<u32>,
    pub automation_id: Option<String>,
    pub name: Option<String>,
    pub control_type: Option<String>,
    pub role: Option<String>,
    pub index: Option<usize>,
    pub value: Option<String>,
    pub expect_text: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub coord_space: Option<String>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub move_x: Option<f64>,
    pub move_y: Option<f64>,
    pub intent_id: Option<String>,
}

impl UiActionRequest {
    pub fn to_args(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("action".into(), json!(self.action));
        if let Some(v) = &self.window_id {
            obj.insert("window_id".into(), json!(v));
        }
        if let Some(v) = &self.window_title {
            obj.insert("window_title".into(), json!(v));
        }
        if let Some(v) = &self.process_name {
            obj.insert("process_name".into(), json!(v));
        }
        if let Some(v) = &self.frame_id {
            obj.insert("frame_id".into(), json!(v));
        }
        if let Some(v) = self.mark {
            obj.insert("mark".into(), json!(v));
        }
        if let Some(v) = &self.automation_id {
            obj.insert("automation_id".into(), json!(v));
        }
        if let Some(v) = &self.name {
            obj.insert("name".into(), json!(v));
        }
        if let Some(v) = &self.control_type {
            obj.insert("control_type".into(), json!(v));
        }
        if let Some(v) = &self.role {
            obj.insert("role".into(), json!(v));
        }
        if let Some(v) = self.index {
            obj.insert("index".into(), json!(v));
        }
        if let Some(v) = &self.value {
            obj.insert("value".into(), json!(v));
        }
        if let Some(v) = &self.expect_text {
            obj.insert("expect_text".into(), json!(v));
        }
        if let Some(v) = self.x {
            obj.insert("x".into(), json!(v));
        }
        if let Some(v) = self.y {
            obj.insert("y".into(), json!(v));
        }
        if let Some(v) = &self.coord_space {
            obj.insert("coord_space".into(), json!(v));
        }
        if let Some(v) = self.width {
            obj.insert("width".into(), json!(v));
        }
        if let Some(v) = self.height {
            obj.insert("height".into(), json!(v));
        }
        if let Some(v) = self.move_x {
            obj.insert("move_x".into(), json!(v));
        }
        if let Some(v) = self.move_y {
            obj.insert("move_y".into(), json!(v));
        }
        if let Some(v) = &self.intent_id {
            obj.insert("intent_id".into(), json!(v));
        }
        Value::Object(obj)
    }
}

pub fn parse_ui_action_name(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "invoke" => Ok("invoke"),
        "focus" => Ok("focus"),
        "select" => Ok("select"),
        "toggle" => Ok("toggle"),
        "set_value" => Ok("set_value"),
        "get_value" => Ok("get_value"),
        "expand" => Ok("expand"),
        "collapse" => Ok("collapse"),
        "scroll_into_view" => Ok("scroll_into_view"),
        "window_state" => Ok("window_state"),
        "resize" => Ok("resize"),
        "move_element" => Ok("move_element"),
        other => Err(format!(
            "Unknown action '{other}'. Expected invoke, focus, select, toggle, set_value, get_value, expand, collapse, scroll_into_view, window_state, resize, or move_element."
        )),
    }
}

pub fn parse_window_visual_state(raw: &str) -> Result<WindowVisualState, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "normal" => Ok(WindowVisualState_Normal),
        "maximized" => Ok(WindowVisualState_Maximized),
        "minimized" => Ok(WindowVisualState_Minimized),
        other => Err(format!(
            "Invalid window_state value '{other}'. Expected 'normal', 'maximized', or 'minimized'."
        )),
    }
}

pub fn window_visual_state_name(st: WindowVisualState) -> &'static str {
    if st == WindowVisualState_Normal {
        "normal"
    } else if st == WindowVisualState_Maximized {
        "maximized"
    } else if st == WindowVisualState_Minimized {
        "minimized"
    } else {
        "unknown"
    }
}

pub fn parse_resize_dims(a: &Value) -> Result<(f64, f64), String> {
    let w = a
        .get("width")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or("action='resize' requires positive finite numeric 'width'.")?;
    let h = a
        .get("height")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or("action='resize' requires positive finite numeric 'height'.")?;
    Ok((w, h))
}

pub fn parse_move_coords(a: &Value) -> Result<(f64, f64), String> {
    let x = a
        .get("move_x")
        .or_else(|| a.get("x"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or("action='move_element' requires finite numeric 'move_x' (or 'x').")?;
    let y = a
        .get("move_y")
        .or_else(|| a.get("y"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or("action='move_element' requires finite numeric 'move_y' (or 'y').")?;
    Ok((x, y))
}

/// Pure pre-validation of `desktop_ui_action` arguments before prompting or executing COM calls.
pub fn validate_ui_action_args(a: &Value) -> Result<&'static str, String> {
    let raw = a["action"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Missing action")?;
    let action = parse_ui_action_name(raw)?;
    if !matches!(
        a.get("coord_space").and_then(Value::as_str),
        None | Some("screen" | "screenshot" | "normalized")
    ) {
        return Err("Unknown coordinate space".into());
    }
    match action {
        "set_value" => {
            let v = a["value"]
                .as_str()
                .ok_or("action='set_value' requires string 'value'.")?;
            if v.chars().count() > MAX_TYPED_CHARS {
                return Err(format!(
                    "Invalid value (exceeds {MAX_TYPED_CHARS} characters)."
                ));
            }
        }
        "window_state" => {
            let v = a["value"]
                .as_str()
                .ok_or("action='window_state' requires value ('normal', 'maximized', or 'minimized').")?;
            let _ = parse_window_visual_state(v)?;
        }
        "resize" => {
            let _ = parse_resize_dims(a)?;
        }
        "move_element" => {
            let _ = parse_move_coords(a)?;
        }
        _ => {}
    }
    Ok(action)
}

pub struct NativeAction;

impl Tool for NativeAction {
    fn id(&self) -> &'static str {
        "desktop_ui_action"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Run a Windows UIA action on a control (works covered/offscreen; auto-scrolls; focus reveals window). Match by mark, automation_id, name, control_type/role, index, or x/y.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type": "string"},
                    "window_title": {"type": "string"},
                    "process_name": {"type": "string"},
                    "frame_id": {"type": "string"},
                    "mark": {"type": "integer", "minimum": 1},
                    "automation_id": {"type": "string"},
                    "name": {"type": "string"},
                    "control_type": {"type": "string", "description": "UIA type (Button, TabItem, ListItem, Edit, CheckBox, TreeItem)"},
                    "role": {"type": "string", "description": "Alias for control_type"},
                    "index": {"type": "integer", "minimum": 0, "description": "0-based match index"},
                    "action": {
                        "type": "string",
                        "enum": [
                            "invoke",
                            "focus",
                            "select",
                            "toggle",
                            "set_value",
                            "get_value",
                            "expand",
                            "collapse",
                            "scroll_into_view",
                            "window_state",
                            "resize",
                            "move_element"
                        ]
                    },
                    "value": {"type": "string", "description": "For set_value, or normal/maximized/minimized for window_state"},
                    "width": {"type": "number", "description": "Target width for resize"},
                    "height": {"type": "number", "description": "Target height for resize"},
                    "move_x": {"type": "number", "description": "Target X for move_element"},
                    "move_y": {"type": "number", "description": "Target Y for move_element"},
                    "expect_text": {"type": "string"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                    "coord_space": {"type": "string", "enum": ["screen", "screenshot", "normalized"]},
                    "intent_id": {"type": "string"}
                },
                "required": ["action"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            match run(args, ctx).await {
                Ok(v) | Err(v) => v,
            }
        })
    }
}

fn err_val(msg: impl Into<String>) -> Value {
    json!({"success": false, "error": msg.into()})
}

fn emit_uia_visual_cues_from_meta(
    bounds: [i32; 4],
    el_name: &str,
    el_ct: &str,
    mark: Option<u32>,
    fallback_action: &str,
    emit_ripple: bool,
) {
    let [left, top, w, h] = bounds;
    if w <= 0 || h <= 0 {
        return;
    }
    let cx = left + w / 2;
    let cy = top + h / 2;
    let short: String = if !el_name.trim().is_empty() {
        el_name.trim().chars().take(28).collect()
    } else if !el_ct.is_empty() {
        el_ct.to_string()
    } else {
        fallback_action.to_string()
    };
    let label = if let Some(m) = mark {
        format!("UIA [{m}] · {short}")
    } else {
        format!("UIA · {short}")
    };
    crate::activity::emit_selection_box(bounds, &label, mark, crate::activity::CursorMode::Uia);
    crate::activity::emit_cursor_move(cx, cy, &label, crate::activity::CursorMode::Uia);
    if emit_ripple {
        crate::activity::emit_click_ripple(cx, cy, false, false, crate::activity::CursorMode::Uia);
    }
}

unsafe fn extract_element_visual_meta(el: &IUIAutomationElement) -> Option<([i32; 4], String, String)> {
    let rect = unsafe { el.CurrentBoundingRectangle() }.ok()?;
    let w = (rect.right - rect.left).max(0);
    let h = (rect.bottom - rect.top).max(0);
    if w <= 0 || h <= 0 {
        return None;
    }
    let bounds = [rect.left, rect.top, w, h];
    let el_name = unsafe { el.CurrentName() }
        .map(|b| b.to_string())
        .unwrap_or_default();
    let el_ct = unsafe { el.CurrentControlType() }
        .map(control_type_name)
        .unwrap_or("Control")
        .to_string();
    Some((bounds, el_name, el_ct))
}

unsafe fn emit_uia_visual_cues(
    el: &IUIAutomationElement,
    mark: Option<u32>,
    fallback_action: &str,
    emit_ripple: bool,
) -> Option<[i32; 4]> {
    let (bounds, el_name, el_ct) = unsafe { extract_element_visual_meta(el) }?;
    emit_uia_visual_cues_from_meta(bounds, &el_name, &el_ct, mark, fallback_action, emit_ripple);
    Some(bounds)
}

unsafe fn find_element_for_mark(
    ui: &IUIAutomation,
    hwnd: HWND,
    mark: &crate::control::MarkTarget,
    allow_disabled: bool,
    cancel: &AtomicBool,
) -> Result<IUIAutomationElement, String> {
    let mut pid = 0u32;
    if !hwnd.0.is_null() {
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    }
    let matches_mark_identity = |el: &IUIAutomationElement| -> bool {
        let enabled = unsafe { el.CurrentIsEnabled() }.is_ok_and(|b| b.as_bool());
        let is_pwd = unsafe { el.CurrentIsPassword() }.map_or(true, |b| b.as_bool());
        if (!enabled && !allow_disabled) || is_pwd {
            return false;
        }
        if pid != 0 && unsafe { el.CurrentProcessId() }.ok() != Some(pid as i32) {
            return false;
        }
        let ct = unsafe { el.CurrentControlType() }
            .map(control_type_name)
            .unwrap_or("Control");
        let name = unsafe { el.CurrentName() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let auto_id = unsafe { el.CurrentAutomationId() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let ct_ok = ct.eq_ignore_ascii_case(&mark.control_type);
        let id_ok =
            !mark.automation_id.is_empty() && auto_id.eq_ignore_ascii_case(&mark.automation_id);
        let name_ok = !mark.name.is_empty() && name.trim().eq_ignore_ascii_case(mark.name.trim());
        if !mark.automation_id.is_empty() {
            id_ok && (ct_ok || name_ok || mark.name.is_empty())
        } else if !mark.name.is_empty() {
            ct_ok && name_ok
        } else {
            ct_ok
        }
    };

    // Fast O(1) probe at mark.center (walking up 2 ancestors in case point hits inner Text/Image).
    if let Ok(mut cur) = unsafe {
        ui.ElementFromPoint(POINT {
            x: mark.center[0],
            y: mark.center[1],
        })
    } {
        let walker = unsafe { ui.ControlViewWalker() }.ok();
        for _ in 0..3 {
            if matches_mark_identity(&cur) {
                return Ok(cur);
            }
            let Some(ref w) = walker else {
                break;
            };
            match unsafe { w.GetParentElement(&cur) } {
                Ok(parent) => cur = parent,
                Err(_) => break,
            }
        }
    }

    // Occlusion-safe cached BFS within the target window, disambiguating by closest bounding-rect
    // center to `mark.center` so duplicate labels and covered windows resolve reliably.
    if hwnd.0.is_null() {
        return Err("Target window unavailable for mark resolution.".into());
    }
    let root = unsafe { ui.ElementFromHandle(hwnd) }
        .map_err(|e| target::diagnose_input_error(hwnd, e.to_string()))?;
    let walker = unsafe { ui.ControlViewWalker() }.map_err(|e| e.to_string())?;
    let cache = build_uia_cache_request(ui)?;
    let root_cached = unsafe { root.BuildUpdatedCache(&cache) }.map_err(|e| e.to_string())?;

    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
    queue.push_back((root_cached, 0));
    let mut visited = 0usize;
    let mut best: Option<(i32, IUIAutomationElement)> = None;

    while let Some((el, depth)) = queue.pop_front() {
        if cancel.load(Ordering::Acquire) {
            return Err("Native control search interrupted".into());
        }
        visited += 1;
        if visited > 5000 {
            break;
        }
        if depth > 0 {
            let enabled = unsafe { el.CachedIsEnabled() }.is_ok_and(|b| b.as_bool());
            let is_pwd = unsafe { el.CachedIsPassword() }.map_or(true, |b| b.as_bool());
            if (enabled || allow_disabled) && !is_pwd {
                let rect = unsafe { el.CachedBoundingRectangle() }.unwrap_or_default();
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                if w > 0 && h > 0 {
                    let cx = rect.left + w / 2;
                    let cy = rect.top + h / 2;
                    let dist = (cx - mark.center[0]).abs() + (cy - mark.center[1]).abs();
                    let ct = unsafe { el.CachedControlType() }
                        .map(control_type_name)
                        .unwrap_or("Control");
                    let el_id = unsafe { el.CachedAutomationId() }
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    let el_name = unsafe { el.CachedName() }
                        .map(|b| b.to_string())
                        .unwrap_or_default();

                    let id_exact = !mark.automation_id.is_empty()
                        && el_id.eq_ignore_ascii_case(&mark.automation_id);
                    let name_exact = !mark.name.is_empty()
                        && el_name.trim().eq_ignore_ascii_case(mark.name.trim());
                    let ct_exact = ct.eq_ignore_ascii_case(&mark.control_type);

                    let max_dist = if id_exact { 120 } else { 48 };
                    let identity_ok = id_exact || (ct_exact && (mark.name.is_empty() || name_exact));
                    if dist <= max_dist && identity_ok {
                        let mut score = -dist;
                        if id_exact {
                            score += 120;
                        }
                        if name_exact {
                            score += 70;
                        }
                        if ct_exact {
                            score += 40;
                        }
                        if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                            best = Some((score, el.clone()));
                        }
                    }
                }
            }
        }
        if depth >= 20 {
            continue;
        }
        if let Ok(mut child) = unsafe { walker.GetFirstChildElementBuildCache(&el, &cache) } {
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err("Native control search interrupted".into());
                }
                queue.push_back((child.clone(), depth + 1));
                match unsafe { walker.GetNextSiblingElementBuildCache(&child, &cache) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }

    best.map(|(_, el)| el)
        .ok_or_else(|| format!("Mark [{}] target control moved or is no longer available.", mark.id))
}

fn candidate_summary(el: &IUIAutomationElement, index: usize) -> Value {
    unsafe {
        let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
        let auto_id = el
            .CurrentAutomationId()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let ct = el
            .CurrentControlType()
            .map(control_type_name)
            .unwrap_or("Control");
        let rect = el.CurrentBoundingRectangle().unwrap_or_default();
        let w = (rect.right - rect.left).max(0);
        let h = (rect.bottom - rect.top).max(0);
        let offscreen = el.CurrentIsOffscreen().is_ok_and(|b| b.as_bool());
        let mut item = json!({
            "index": index,
            "name": name.chars().take(120).collect::<String>(),
            "control_type": ct,
            "rect": [rect.left, rect.top, w, h],
        });
        if !auto_id.is_empty() {
            item["automation_id"] = json!(auto_id);
        }
        if offscreen {
            item["offscreen"] = json!(true);
        }
        item
    }
}

unsafe fn find_matching_controls_bfs(
    ui: &IUIAutomation,
    root: &IUIAutomationElement,
    id_filter: &str,
    name_filter: &str,
    type_filter: Option<&str>,
    allow_disabled: bool,
    cancel: &AtomicBool,
) -> Result<Vec<IUIAutomationElement>, String> {
    let walker = unsafe { ui.ControlViewWalker() }.map_err(|e| e.to_string())?;
    let cache = build_uia_cache_request(ui)?;
    let root_cached = unsafe { root.BuildUpdatedCache(&cache) }.map_err(|e| e.to_string())?;

    let id_lower = id_filter.to_ascii_lowercase();
    let name_lower = name_filter.to_ascii_lowercase();

    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
    queue.push_back((root_cached, 0));

    let mut exact_matches = Vec::new();
    let mut sub_matches = Vec::new();
    let mut visited = 0usize;
    const MAX_VISITED: usize = 5000;
    const MAX_DEPTH: usize = 20;

    while let Some((el, depth)) = queue.pop_front() {
        if cancel.load(Ordering::Acquire) {
            return Err("Native control search interrupted".into());
        }
        visited += 1;
        if visited > MAX_VISITED {
            break;
        }

        if depth > 0 {
            let enabled = unsafe { el.CachedIsEnabled() }.is_ok_and(|b| b.as_bool());
            let is_password = unsafe { el.CachedIsPassword() }.map_or(true, |b| b.as_bool());
            if (enabled || allow_disabled) && !is_password {
                let ct = unsafe { el.CachedControlType() }
                    .map(control_type_name)
                    .unwrap_or("Control");
                let type_ok = type_filter.is_none_or(|t| ct.eq_ignore_ascii_case(t));
                if type_ok {
                    let el_id = unsafe { el.CachedAutomationId() }
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    let el_name = unsafe { el.CachedName() }
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    let el_id_lower = el_id.to_ascii_lowercase();
                    let el_name_lower = el_name.to_ascii_lowercase();

                    let id_ok = id_lower.is_empty() || el_id_lower.contains(&id_lower);
                    let name_ok = name_lower.is_empty() || el_name_lower.contains(&name_lower);
                    if id_ok && name_ok {
                        let is_exact = (id_lower.is_empty() || el_id_lower == id_lower)
                            && (name_lower.is_empty() || el_name_lower == name_lower);
                        if is_exact {
                            exact_matches.push(el.clone());
                        } else {
                            sub_matches.push(el.clone());
                        }
                    }
                }
            }
        }

        if depth >= MAX_DEPTH {
            continue;
        }
        if let Ok(mut child) = unsafe { walker.GetFirstChildElementBuildCache(&el, &cache) } {
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err("Native control search interrupted".into());
                }
                queue.push_back((child.clone(), depth + 1));
                match unsafe { walker.GetNextSiblingElementBuildCache(&child, &cache) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }

    if !exact_matches.is_empty() {
        Ok(exact_matches)
    } else {
        Ok(sub_matches)
    }
}

async fn run(a: Value, ctx: &ToolContext) -> Result<Value, Value> {
    run_with_options(a, ctx, true, true, None).await
}

/// Executes an extended UIA action request (`UiActionRequest`), supporting `width`/`height`
/// (for `resize`) and `move_x`/`move_y` (for `move_element`) alongside `value`.
#[allow(dead_code)]
pub(crate) async fn perform_ui_action_extended(
    req: UiActionRequest,
    ctx: &ToolContext,
    require_confirm: bool,
    claim_action: bool,
    frame_override: Option<crate::control::Frame>,
) -> Result<Value, Value> {
    run_with_options(
        req.to_args(),
        ctx,
        require_confirm,
        claim_action,
        frame_override,
    )
    .await
}

pub(crate) async fn run_with_options(
    mut a: Value,
    ctx: &ToolContext,
    require_confirm: bool,
    claim_action: bool,
    frame_override: Option<crate::control::Frame>,
) -> Result<Value, Value> {
    if !ctx.settings.is_tool_enabled("desktop_ui_tree", true) {
        return Err(err_val("UI inspection disabled"));
    }
    crate::elevated_broker::set_default_data_dir(&ctx.data_dir);
    let action = validate_ui_action_args(&a).map_err(err_val)?.to_string();
    a["action"] = json!(action);

    // Resolve optional Set-of-Mark ID or screenshot/normalized coordinates via Frame.
    let mut resolved_mark: Option<crate::control::MarkTarget> = None;
    let mut frame_win: Option<target::Window> = None;
    let needs_frame = a.get("mark").is_some()
        || matches!(
            a.get("coord_space").and_then(Value::as_str),
            Some("screenshot" | "normalized")
        );
    let active_frame = if needs_frame {
        let f = match frame_override {
            Some(f) => f,
            None => crate::control::Frame::latest("desktop", &capture::stamp()).map_err(err_val)?,
        };
        if let Some((w, _)) = &f.window {
            frame_win = Some(w.clone());
        }
        Some(f)
    } else {
        None
    };

    if let Some(mark_val) = a.get("mark") {
        let mark_id = mark_val
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n >= 1)
            .ok_or_else(|| err_val("Invalid mark id (expected integer >= 1)."))?;
        let f = active_frame
            .as_ref()
            .ok_or_else(|| err_val("No current frame for mark resolution. Run desktop_observe first."))?;
        let mt = f
            .resolve_mark(mark_id)
            .ok_or_else(|| {
                err_val(format!(
                    "Unknown mark [{mark_id}] on current frame ({} marks available). Run desktop_observe to refresh marks.",
                    f.marks_len()
                ))
            })?
            .clone();
        resolved_mark = Some(mt);
    }

    if action == "move_element" {
        if a.get("move_x").is_none()
            && a.get("move_y").is_none()
            && (a.get("x").is_some() || a.get("y").is_some())
        {
            if matches!(
                a.get("coord_space").and_then(Value::as_str),
                Some("screenshot" | "normalized")
            ) {
                let (px, py) = input::point(&a, "x", "y", active_frame.as_ref()).map_err(err_val)?;
                a["move_x"] = json!(f64::from(px));
                a["move_y"] = json!(f64::from(py));
            } else {
                let (tx, ty) = parse_move_coords(&a).map_err(err_val)?;
                a["move_x"] = json!(tx);
                a["move_y"] = json!(ty);
            }
        }
    } else if a.get("x").is_some() || a.get("y").is_some() {
        let (px, py) = input::point(&a, "x", "y", active_frame.as_ref()).map_err(err_val)?;
        a["x"] = json!(px);
        a["y"] = json!(py);
    }

    let has_window_selector = a.get("window_id").is_some()
        || a.get("window_title").is_some()
        || a.get("process_name").is_some();
    let win = if has_window_selector {
        let selected = target::select_any(&a, ctx).map_err(err_val)?;
        if !matches!(action.as_str(), "focus" | "window_state")
            && !selected.is_visible_and_restored()
        {
            let state = target::window_state(selected.handle());
            return Err(json!({
                "success": false,
                "window_id": selected.id,
                "window_state": state,
                "error": format!(
                    "Target window '{}' (window_id='{}') is currently {state}. Restore it with desktop_window(window_id='{}', action='restore') or desktop_ui_action(window_id='{}', action='focus') first, then retry.",
                    target::window_title(selected.handle()),
                    selected.id,
                    selected.id,
                    selected.id,
                ),
            }));
        }
        Some(selected)
    } else if let Some(w) = frame_win {
        Some(w)
    } else if let Some(mt) = &resolved_mark
        && mt.hwnd != 0
    {
        target::register_hwnd(HWND(mt.hwnd as *mut _), ctx).ok()
    } else {
        None
    };

    let expect = if a.get("expect_text").is_some() {
        if win.is_none() {
            return Err(err_val("Expected text needs an explicit window"));
        }
        Some(
            a["expect_text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| err_val("Missing expected text"))?
                .to_owned(),
        )
    } else {
        None
    };

    let id_filter = a["automation_id"].as_str().unwrap_or("").trim().to_string();
    let name_filter = a["name"].as_str().unwrap_or("").trim().to_string();
    let type_filter = a["control_type"]
        .as_str()
        .or_else(|| a["role"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mark_id_out = resolved_mark.as_ref().map(|m| m.id);

    let scoped = win.clone();
    let sig = capture::stamp();

    if action != "get_value" {
        if require_confirm {
            let mark_desc = resolved_mark
                .as_ref()
                .map(|m| format!("[{}] {} \"{}\"", m.id, m.control_type, m.name))
                .unwrap_or_else(|| {
                    format!(
                        "{} {} ({})",
                        name_filter,
                        id_filter,
                        type_filter.as_deref().unwrap_or("*")
                    )
                });
            if !confirm_desktop(
                ctx,
                &action,
                &format!(
                    "{mark_desc} in {}",
                    if let Some(w) = &win {
                        json!({"window_id": w.id, "window_title": target::window_title(w.handle())})
                    } else {
                        read_active_window()["title"].clone()
                    }
                ),
            )
            .await
            {
                return Err(err_val("Declined"));
            }
        }
        if claim_action {
            crate::control::claim("desktop", None, &action).map_err(err_val)?;
        } else {
            crate::control::check().map_err(err_val)?;
        }
    }

    let _control_active = if action != "get_value" {
        Some(ControlActiveGuard::arm())
    } else {
        None
    };
    let _activity = if action != "get_value" {
        Some(crate::activity::input())
    } else {
        None
    };

    let (target_hwnd_u64, target_pid, use_broker) = {
        let target_hwnd = win
            .as_ref()
            .map(|w| w.handle())
            .or_else(|| {
                resolved_mark
                    .as_ref()
                    .filter(|m| m.hwnd != 0)
                    .map(|m| HWND(m.hwnd as *mut _))
            })
            .or_else(|| {
                if action == "move_element" {
                    return None;
                }
                let (Some(x), Some(y)) = (
                    a.get("x").and_then(Value::as_i64),
                    a.get("y").and_then(Value::as_i64),
                ) else {
                    return None;
                };
                let h = target::top_window_at_ignoring_own_overlays((x as i32, y as i32));
                (!h.0.is_null()).then_some(h)
            })
            .unwrap_or_else(|| unsafe { GetForegroundWindow() });
        let hwnd_u64 = target_hwnd.0 as usize as u64;
        let pid = win
            .as_ref()
            .map(|w| w.pid)
            .unwrap_or_else(|| target::pid_for_hwnd(target_hwnd));
        let broker = !target::current_process_elevated()
            && !target_hwnd.0.is_null()
            && target::is_window_elevated(target_hwnd);
        (hwnd_u64, pid, broker)
    };
    let before_wins = if action != "get_value" && target_pid != 0 {
        target::snapshot_pid_windows(target_pid)
    } else {
        Vec::new()
    };

    if action != "get_value" && target_hwnd_u64 != 0 {
        crate::input_watch::record_agent_window_action(target_hwnd_u64);
    }

    let mut did_attach_pid_diff = false;
    let mut out = if use_broker {
        let mut emitted_from_mark = false;
        if action != "get_value"
            && let Some(mt) = &resolved_mark
        {
            let emit_ripple = action != "scroll_into_view";
            emit_uia_visual_cues_from_meta(
                mt.rect,
                &mt.name,
                &mt.control_type,
                Some(mt.id),
                &action,
                emit_ripple,
            );
            emitted_from_mark = true;
        }

        let data_dir = ctx.data_dir.clone();
        let hwnd_raw = target_hwnd_u64;
        let args_for_broker = a.clone();
        let mark_for_broker = resolved_mark.clone();
        let mut broker_out = tokio::task::spawn_blocking(move || {
            crate::elevated_broker::ui_action(&data_dir, hwnd_raw, args_for_broker, mark_for_broker)
        })
        .await
        .map_err(|e| err_val(e.to_string()))??;

        let visual_bounds = broker_out.as_object_mut().and_then(|obj| {
            let b = obj.remove("_visual_bounds")?;
            let n = obj
                .remove("_visual_name")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            let ct = obj
                .remove("_visual_control_type")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "Control".to_string());
            let arr = b.as_array()?;
            if arr.len() == 4 {
                let rect = [
                    arr[0].as_i64()? as i32,
                    arr[1].as_i64()? as i32,
                    arr[2].as_i64()? as i32,
                    arr[3].as_i64()? as i32,
                ];
                Some((rect, n, ct))
            } else {
                None
            }
        });
        if action != "get_value"
            && !emitted_from_mark
            && let Some((bounds, el_name, el_ct)) = visual_bounds
        {
            let emit_ripple = action != "scroll_into_view";
            emit_uia_visual_cues_from_meta(
                bounds,
                &el_name,
                &el_ct,
                mark_id_out,
                &action,
                emit_ripple,
            );
        }
        broker_out["via_elevated_broker"] = json!(true);
        broker_out
    } else {
        let lease = gestu_llm::control::TURN.try_with(|s| s.lease()).ok();
        let lease_poll = lease.clone();
        let generation = gestu_llm::control::generation();
        let expired = Arc::new(AtomicBool::new(false));
        struct Cancel(Arc<AtomicBool>);
        impl Drop for Cancel {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _cancel = Cancel(expired.clone());
        let cancel_worker = expired.clone();

        let resolved_info: Arc<Mutex<Option<ResolvedElementInfo>>> = Arc::new(Mutex::new(None));
        let resolved_info_worker = resolved_info.clone();
        let action_dispatched = Arc::new(AtomicBool::new(false));
        let action_dispatched_worker = action_dispatched.clone();

        let a_worker = a.clone();
        let mark_worker = resolved_mark.clone();
        let mut task = tokio::task::spawn_blocking(move || {
            let scoped_hwnd = scoped.as_ref().map(|w| w.handle());
            let check = || -> Result<(), Value> {
                if cancel_worker.load(Ordering::Acquire)
                    || lease.as_ref().is_some_and(|l| !l.valid())
                    || generation != gestu_llm::control::generation()
                    || (scoped.is_none() && capture::stamp() != sig)
                    || scoped.as_ref().is_some_and(|w| w.check().is_err())
                {
                    return Err(err_val("Native control interrupted"));
                }
                Ok(())
            };
            execute_uia_action_impl(
                scoped_hwnd,
                &a_worker,
                mark_worker.as_ref(),
                mark_id_out,
                true,
                &cancel_worker,
                &check,
                Some(&resolved_info_worker),
                Some(&action_dispatched_worker),
            )
        });

        let started = Instant::now();
        let mut poll_tick = tokio::time::interval(Duration::from_millis(UIA_POLL_INTERVAL_MS));
        poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        poll_tick.tick().await;

        let can_open_modal = matches!(action.as_str(), "invoke" | "toggle" | "expand" | "select");
        loop {
            tokio::select! {
                res = &mut task => {
                    break res.map_err(|e| err_val(e.to_string()))??;
                }
                _ = poll_tick.tick() => {
                    if lease_poll.as_ref().is_some_and(|l| !l.valid())
                        || generation != gestu_llm::control::generation()
                    {
                        expired.store(true, Ordering::Release);
                        return Err(err_val("Native control interrupted"));
                    }

                    let elapsed = started.elapsed();
                    let dispatched = action_dispatched.load(Ordering::Acquire);

                    if elapsed >= Duration::from_millis(UIA_MODAL_DETECT_MIN_MS)
                        && target_pid != 0
                        && dispatched
                        && can_open_modal
                    {
                        let after_wins = target::snapshot_pid_windows(target_pid);
                        let diff = target::diff_pid_windows(
                            &before_wins,
                            &after_wins,
                            target_hwnd_u64,
                        );
                        if !diff.new_windows.is_empty() {
                            expired.store(true, Ordering::Release);
                            let mut modal_out = json!({
                                "success": true,
                                "action": action,
                                "delivery": "uia",
                                "modal_dialog_opened": true,
                                "verification": "modal_dialog_opened",
                                "active_window": read_active_window_for(ctx),
                                "note": "Action opened a new modal dialog/popup. Target its window_id directly without calling desktop_list_windows.",
                            });
                            target::attach_pid_window_diff(&mut modal_out, &diff, ctx);
                            did_attach_pid_diff = true;
                            break modal_out;
                        }
                        if diff.target_closed {
                            expired.store(true, Ordering::Release);
                            let mut closed_out = json!({
                                "success": true,
                                "action": action,
                                "delivery": "uia",
                                "verification": "window_closed",
                                "active_window": read_active_window_for(ctx),
                                "note": "Action closed the target dialog/window. Reuse parent_window.window_id directly without calling desktop_list_windows.",
                            });
                            target::attach_pid_window_diff(&mut closed_out, &diff, ctx);
                            did_attach_pid_diff = true;
                            break closed_out;
                        }
                    }

                    if elapsed >= Duration::from_millis(UIA_ACTION_STALL_TIMEOUT_MS) {
                        expired.store(true, Ordering::Release);
                        let final_diff = if target_pid != 0 {
                            let after_wins = target::snapshot_pid_windows(target_pid);
                            Some(target::diff_pid_windows(
                                &before_wins,
                                &after_wins,
                                target_hwnd_u64,
                            ))
                        } else {
                            None
                        };
                        if let Some(ref diff) = final_diff
                            && dispatched
                            && can_open_modal
                        {
                            if !diff.new_windows.is_empty() {
                                let mut modal_out = json!({
                                    "success": true,
                                    "action": action,
                                    "delivery": "uia",
                                    "modal_dialog_opened": true,
                                    "verification": "modal_dialog_opened",
                                    "active_window": read_active_window_for(ctx),
                                    "note": "Action opened a new modal dialog/popup. Target its window_id directly without calling desktop_list_windows.",
                                });
                                target::attach_pid_window_diff(&mut modal_out, diff, ctx);
                                did_attach_pid_diff = true;
                                break modal_out;
                            }
                            if diff.target_closed {
                                let mut closed_out = json!({
                                    "success": true,
                                    "action": action,
                                    "delivery": "uia",
                                    "verification": "window_closed",
                                    "active_window": read_active_window_for(ctx),
                                    "note": "Action closed the target dialog/window. Reuse parent_window.window_id directly without calling desktop_list_windows.",
                                });
                                target::attach_pid_window_diff(&mut closed_out, diff, ctx);
                                did_attach_pid_diff = true;
                                break closed_out;
                            }
                        }

                        let info_opt = resolved_info.lock().ok().and_then(|g| g.clone());
                        if let Some(info) = info_opt {
                            let [l, t, r, b] = info.rect_ltrb;
                            let w = r - l;
                            let h = b - t;
                            if w > 0 && h > 0 {
                                let cx = l + w / 2;
                                let cy = t + h / 2;
                                let window_alive_unchanged = final_diff
                                    .as_ref()
                                    .is_none_or(|d| d.new_windows.is_empty() && !d.target_closed)
                                    && win.as_ref().map_or_else(
                                        || {
                                            target::is_valid_visible_window(HWND(
                                                target_hwnd_u64 as usize as *mut _,
                                            ))
                                        },
                                        |win_ref| win_ref.check().is_ok(),
                                    );
                                // Safe auto-click fallback ONLY for action='invoke' on a visible
                                // Button while target window is still alive and unchanged (e.g. Qt
                                // modal 'OK' button wedged inside nested COM loop).
                                if action == "invoke"
                                    && info.control_type.eq_ignore_ascii_case("Button")
                                    && window_alive_unchanged
                                    && crate::control::check().is_ok()
                                {
                                    let click_args = json!({
                                        "x": cx,
                                        "y": cy,
                                        "coord_space": "screen",
                                        "button": "left",
                                        "reveal": true,
                                    });
                                    let opts = input::InputOptions::macro_step(
                                        resolved_mark.clone(),
                                        None,
                                    );
                                    if let Ok(mut clicked) = input::run_bound_with_options(
                                        "desktop_click",
                                        click_args,
                                        ctx,
                                        win.as_ref(),
                                        opts,
                                    )
                                    .await
                                    {
                                        clicked["action"] = json!("invoke");
                                        clicked["delivery"] = json!("uia_timeout_click_fallback");
                                        clicked["uia_timed_out"] = json!(true);
                                        clicked["fallback_click"] = json!({
                                            "x": cx,
                                            "y": cy,
                                            "coord_space": "screen",
                                        });
                                        clicked["control_type"] = json!(info.control_type);
                                        clicked["control_name"] = json!(info.name);
                                        if target_pid != 0 {
                                            tokio::time::sleep(Duration::from_millis(35)).await;
                                            let after_click =
                                                target::snapshot_pid_windows(target_pid);
                                            let post_diff = target::diff_pid_windows(
                                                &before_wins,
                                                &after_click,
                                                target_hwnd_u64,
                                            );
                                            target::attach_pid_window_diff(
                                                &mut clicked,
                                                &post_diff,
                                                ctx,
                                            );
                                            did_attach_pid_diff = true;
                                        }
                                        break clicked;
                                    }
                                }

                                if matches!(
                                    action.as_str(),
                                    "invoke" | "toggle" | "select" | "expand"
                                ) {
                                    return Err(json!({
                                        "success": false,
                                        "timed_out": true,
                                        "action": action,
                                        "error": "UIA provider timed out after 2.2s. Click fallback_click or inspect with desktop_observe.",
                                        "fallback_click": {
                                            "x": cx,
                                            "y": cy,
                                            "coord_space": "screen",
                                        },
                                        "control_type": info.control_type,
                                        "control_name": info.name,
                                    }));
                                }
                            }
                        }

                        return Err(json!({
                            "success": false,
                            "timed_out": true,
                            "action": action,
                            "error": "UIA provider timed out after 2.2s. Inspect with desktop_observe or desktop_screenshot before retrying.",
                        }));
                    }
                }
            }
        }
    };

    if !did_attach_pid_diff && action != "get_value" && target_pid != 0 {
        if matches!(
            action.as_str(),
            "invoke" | "toggle" | "expand" | "select" | "collapse"
        ) {
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
        let after_wins = target::snapshot_pid_windows(target_pid);
        let diff = target::diff_pid_windows(&before_wins, &after_wins, target_hwnd_u64);
        target::attach_pid_window_diff(&mut out, &diff, ctx);
    }

    if target_hwnd_u64 != 0 && out["window_closed"] != true {
        if action != "get_value" {
            crate::input_watch::record_agent_window_action(target_hwnd_u64);
        }
        crate::input_watch::watch_window(
            target_hwnd_u64,
            target::window_title(HWND(target_hwnd_u64 as usize as *mut _)),
        );
    }

    if let Some(m) = mark_id_out {
        out["mark"] = json!(m);
    }
    if let Some(w) = win {
        out["window_id"] = json!(w.id);
        if let Some(text) = expect
            && out["window_closed"] != true
            && out["modal_dialog_opened"] != true
        {
            target::verify(&mut out, &w, &text, 1200).await;
        }
    }
    Ok(out)
}

pub(crate) fn execute_uia_action_broker(
    hwnd: HWND,
    args: &Value,
    mark: Option<&crate::control::MarkTarget>,
) -> Result<Value, Value> {
    let cancel = AtomicBool::new(false);
    let scoped_hwnd = (!hwnd.0.is_null()).then_some(hwnd);
    let mark_id = mark.map(|m| m.id);
    let check = || -> Result<(), Value> {
        if let Some(h) = scoped_hwnd
            && !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(h)).as_bool() }
        {
            return Err(err_val("Target window closed before UI Automation action ran."));
        }
        Ok(())
    };
    execute_uia_action_impl(
        scoped_hwnd,
        args,
        mark,
        mark_id,
        false,
        &cancel,
        &check,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_uia_action_impl(
    scoped_hwnd: Option<HWND>,
    a_worker: &Value,
    resolved_mark: Option<&crate::control::MarkTarget>,
    mark_id_out: Option<u32>,
    emit_local_cues: bool,
    cancel_worker: &AtomicBool,
    check: &dyn Fn() -> Result<(), Value>,
    resolved_info: Option<&Arc<Mutex<Option<ResolvedElementInfo>>>>,
    action_dispatched: Option<&Arc<AtomicBool>>,
) -> Result<Value, Value> {
    let action_worker = a_worker["action"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_val("Missing action"))?
        .to_ascii_lowercase();
    let id_filter = a_worker["automation_id"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let name_filter = a_worker["name"].as_str().unwrap_or("").trim().to_string();
    let type_filter = a_worker["control_type"]
        .as_str()
        .or_else(|| a_worker["role"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let pick_index = a_worker["index"].as_u64().map(|n| n as usize);

    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let result = (|| -> Result<Value, Value> {
            let coord = |key: &str| -> Result<i32, Value> {
                a_worker[key]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| err_val("Invalid control center"))
            };

            // For action == "focus", restore/reveal the target window first instead of failing
            // with "Focus requires foreground".
            if action_worker == "focus"
                && let Some(h) = scoped_hwnd
            {
                target::activate_window(h).map_err(err_val)?;
                if id_filter.is_empty()
                    && name_filter.is_empty()
                    && type_filter.is_none()
                    && resolved_mark.is_none()
                {
                    return Ok(json!({
                        "success": true,
                        "delivery": "window_activate",
                        "verification": "verified",
                        "active_window": read_active_window(),
                    }));
                }
            }

            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| err_val(e.to_string()))?;

            let is_window_level_action = matches!(
                action_worker.as_str(),
                "window_state" | "resize" | "move_element"
            );
            let effective_scoped = scoped_hwnd.or_else(|| {
                if resolved_mark.is_none() && is_window_level_action {
                    let fg = GetForegroundWindow();
                    (!fg.0.is_null()).then_some(fg)
                } else {
                    None
                }
            });

            let mut pid = 0u32;
            let allow_disabled = action_worker == "get_value";
            let el = if let Some(mt) = resolved_mark {
                let target_h = effective_scoped.unwrap_or_else(|| HWND(mt.hwnd as *mut _));
                if !target_h.0.is_null() {
                    if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(target_h)).as_bool()
                        || (action_worker != "window_state"
                            && (!IsWindowVisible(target_h).as_bool()
                                || IsIconic(target_h).as_bool()))
                    {
                        return Err(err_val(
                            "Window unavailable or minimized. Restore it with desktop_window(action='restore') and inspect again.",
                        ));
                    }
                    GetWindowThreadProcessId(target_h, Some(&mut pid));
                }
                find_element_for_mark(&ui, target_h, mt, allow_disabled, cancel_worker)
                    .map_err(err_val)?
            } else if let Some(h) = effective_scoped {
                if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(h)).as_bool()
                    || (action_worker != "window_state"
                        && (!IsWindowVisible(h).as_bool() || IsIconic(h).as_bool()))
                {
                    return Err(err_val(
                        "Window unavailable or minimized. Restore it with desktop_window(action='restore') and inspect again.",
                    ));
                }
                GetWindowThreadProcessId(h, Some(&mut pid));
                let root = ui
                    .ElementFromHandle(h)
                    .map_err(|e| err_val(target::diagnose_input_error(h, e.to_string())))?;

                if id_filter.is_empty() && name_filter.is_empty() && type_filter.is_none() {
                    if is_window_level_action {
                        root
                    } else {
                        return Err(err_val(
                            "Specify name, automation_id, or control_type/role (or use desktop_window to focus/manage the window itself).",
                        ));
                    }
                } else {
                    // Pass 1: Fast native UIA property FindAll for exact automation_id or name.
                    let mut matches: Vec<IUIAutomationElement> = Vec::new();
                    if !id_filter.is_empty() || !name_filter.is_empty() {
                        let (prop, query) = if !id_filter.is_empty() {
                            (UIA_AutomationIdPropertyId, id_filter.as_str())
                        } else {
                            (UIA_NamePropertyId, name_filter.as_str())
                        };
                        if let Ok(cond) = ui.CreatePropertyCondition(prop, &query.into())
                            && let Ok(list) = root.FindAll(TreeScope_Descendants, &cond)
                            && let Ok(len) = list.Length()
                        {
                            for i in 0..len {
                                let Ok(cand) = list.GetElement(i) else {
                                    continue;
                                };
                                if !allow_disabled
                                    && !cand.CurrentIsEnabled().is_ok_and(|b| b.as_bool())
                                {
                                    continue;
                                }
                                if cand.CurrentIsPassword().map_or(true, |b| b.as_bool()) {
                                    continue;
                                }
                                if !name_filter.is_empty() && !id_filter.is_empty() {
                                    let n = cand
                                        .CurrentName()
                                        .map(|s| s.to_string())
                                        .unwrap_or_default();
                                    if !n.eq_ignore_ascii_case(&name_filter) {
                                        continue;
                                    }
                                }
                                if let Some(tf) = type_filter.as_deref() {
                                    let ct = cand
                                        .CurrentControlType()
                                        .map(control_type_name)
                                        .unwrap_or("Control");
                                    if !ct.eq_ignore_ascii_case(tf) {
                                        continue;
                                    }
                                }
                                matches.push(cand);
                            }
                        }
                    }

                    // Pass 2: Case-insensitive substring fallback via fast cached BFS.
                    if matches.is_empty() {
                        matches = find_matching_controls_bfs(
                            &ui,
                            &root,
                            &id_filter,
                            &name_filter,
                            type_filter.as_deref(),
                            allow_disabled,
                            cancel_worker,
                        )
                        .map_err(err_val)?;
                    }

                    if matches.is_empty() {
                        if !target::current_process_elevated() && target::is_window_elevated(h) {
                            return Err(json!({
                                "success": false,
                                "elevated": true,
                                "error": target::uipi_blocked_error(),
                            }));
                        }
                        return Err(err_val(
                            "No matching enabled control found in the selected window. Inspect desktop_ui_tree with query.",
                        ));
                    }

                    let element = if let Some(idx) = pick_index {
                        if idx >= matches.len() {
                            let candidates: Vec<Value> = matches
                                .iter()
                                .take(8)
                                .enumerate()
                                .map(|(i, c)| candidate_summary(c, i))
                                .collect();
                            return Err(json!({
                                "success": false,
                                "error": format!("index {idx} out of range (matched {} controls).", matches.len()),
                                "match_count": matches.len(),
                                "candidates": candidates,
                            }));
                        }
                        matches.swap_remove(idx)
                    } else if matches.len() == 1 {
                        matches.pop().unwrap()
                    } else {
                        let candidates: Vec<Value> = matches
                            .iter()
                            .take(8)
                            .enumerate()
                            .map(|(i, c)| candidate_summary(c, i))
                            .collect();
                        return Err(json!({
                            "success": false,
                            "error": format!(
                                "Multiple controls matched ({}). Specify index (0..{}), automation_id, or control_type.",
                                matches.len(),
                                matches.len().saturating_sub(1)
                            ),
                            "match_count": matches.len(),
                            "candidates": candidates,
                        }));
                    };

                    if action_worker != "move_element"
                        && (a_worker.get("x").is_some() || a_worker.get("y").is_some())
                    {
                        let rect = element
                            .CurrentBoundingRectangle()
                            .map_err(|e| err_val(e.to_string()))?;
                        if !(rect.left..rect.right).contains(&coord("x")?)
                            || !(rect.top..rect.bottom).contains(&coord("y")?)
                        {
                            return Err(err_val("Control position changed"));
                        }
                    }
                    element
                }
            } else {
                let fg = GetForegroundWindow();
                GetWindowThreadProcessId(fg, Some(&mut pid));
                let el = ui
                    .ElementFromPoint(POINT {
                        x: coord("x")?,
                        y: coord("y")?,
                    })
                    .map_err(|e| err_val(target::diagnose_input_error(fg, e.to_string())))?;
                if pid == 0
                    || el.CurrentProcessId().ok() != Some(pid as i32)
                    || (id_filter.is_empty() && name_filter.is_empty())
                    || (!id_filter.is_empty()
                        && !el
                            .CurrentAutomationId()
                            .map(|s| s.to_string())
                            .unwrap_or_default()
                            .eq_ignore_ascii_case(&id_filter))
                    || (!name_filter.is_empty()
                        && !el
                            .CurrentName()
                            .map(|s| s.to_string())
                            .unwrap_or_default()
                            .to_ascii_lowercase()
                            .contains(&name_filter.to_ascii_lowercase()))
                {
                    return Err(err_val(
                        "Target at coordinates did not match expected control. Inspect again or pass window_id.",
                    ));
                }
                el
            };

            if pid == 0
                || el.CurrentProcessId().ok() != Some(pid as i32)
                || (!allow_disabled && !el.CurrentIsEnabled().is_ok_and(|b| b.as_bool()))
                || el.CurrentIsPassword().map_or(true, |b| b.as_bool())
            {
                return Err(err_val(
                    "Target changed, disabled, or password-protected. Inspect the window again.",
                ));
            }

            // Auto-scroll offscreen controls into view instead of rejecting them!
            let mut scrolled_into_view = false;
            if !matches!(
                action_worker.as_str(),
                "get_value" | "scroll_into_view" | "window_state" | "resize" | "move_element"
            ) && el.CurrentIsOffscreen().is_ok_and(|b| b.as_bool())
                && let Ok(scroll_pat) = el
                    .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
            {
                if scroll_pat.ScrollIntoView().is_ok() {
                    scrolled_into_view = true;
                    std::thread::sleep(Duration::from_millis(35));
                }
            }

            let target_hwnd = effective_scoped.unwrap_or_else(|| GetForegroundWindow());

            let uia_err = |e: windows::core::Error| -> Value {
                let raw = format!("UI Automation: {e}. Check the result before retrying.");
                err_val(target::diagnose_input_error(target_hwnd, raw))
            };

            // Record the resolved element's screen bounds BEFORE calling Invoke()/Toggle()/Expand()
            // so stalled COM modal-loop calls can recover immediately with exact fallback coords.
            if let Some(slot) = resolved_info
                && let Ok(rect) = el.CurrentBoundingRectangle()
                && rect.right > rect.left
                && rect.bottom > rect.top
            {
                let el_ct = el
                    .CurrentControlType()
                    .map(control_type_name)
                    .unwrap_or("Control")
                    .to_string();
                let el_name = el
                    .CurrentName()
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(ResolvedElementInfo {
                        rect_ltrb: [rect.left, rect.top, rect.right, rect.bottom],
                        control_type: el_ct,
                        name: el_name,
                    });
                }
            }

            let mark_dispatched = || {
                if let Some(flag) = action_dispatched {
                    flag.store(true, Ordering::Release);
                }
            };

            // Emit zero-hijack Agent Cursor visual cues locally, or capture metadata for the parent.
            let visual_meta = if action_worker != "get_value" {
                if emit_local_cues {
                    let emit_ripple = action_worker != "scroll_into_view";
                    emit_uia_visual_cues(&el, mark_id_out, &action_worker, emit_ripple);
                    None
                } else {
                    extract_element_visual_meta(&el)
                }
            } else {
                None
            };

            let mut delivery = "uia";
            let mut extra = serde_json::Map::new();
            let verified = match action_worker.as_str() {
                "focus" => {
                    check()?;
                    mark_dispatched();
                    el.SetFocus().map_err(uia_err)?;
                    el.CurrentHasKeyboardFocus().is_ok_and(|b| b.as_bool())
                }
                "invoke" => {
                    // WinForms' UIA provider can activate an obscured window during Invoke.
                    // Deliver the push-button notification to its parent without synthesizing mouse input.
                    let message = scoped_hwnd.and_then(|win_h| {
                        use windows::Win32::UI::WindowsAndMessaging::*;
                        if GetForegroundWindow() == win_h
                            || el.CurrentControlType().ok() != Some(UIA_ButtonControlTypeId)
                        {
                            return None;
                        }
                        let h = el.CurrentNativeWindowHandle().ok()?;
                        let mut class = [0u16; 128];
                        let n = GetClassNameW(h, &mut class).max(0) as usize;
                        let class = String::from_utf16_lossy(&class[..n]).to_ascii_lowercase();
                        if !class.starts_with("windowsforms")
                            || !class.contains(".button.")
                            || GetAncestor(h, GA_ROOT) != win_h
                        {
                            return None;
                        }
                        Some((GetParent(h).ok()?, GetDlgCtrlID(h) as u16, h))
                    });
                    if let Some((parent, ctrl, h)) = message {
                        use windows::Win32::{Foundation::WPARAM, UI::WindowsAndMessaging::*};
                        check()?;
                        mark_dispatched();
                        let notification =
                            WPARAM(usize::from(ctrl) | ((BN_CLICKED as usize) << 16));
                        if SendMessageTimeoutW(
                            parent,
                            WM_COMMAND,
                            notification,
                            LPARAM(h.0 as isize),
                            SMTO_ABORTIFHUNG,
                            500,
                            None,
                        )
                        .0 == 0
                        {
                            return Err(err_val(
                                "Button notification outcome unknown. Inspect before repeating.",
                            ));
                        }
                        delivery = "button_notification";
                    } else if let Ok(p) =
                        el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    {
                        check()?;
                        mark_dispatched();
                        p.Invoke().map_err(uia_err)?;
                    } else if let Ok(legacy) = el
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        )
                    {
                        check()?;
                        mark_dispatched();
                        legacy.DoDefaultAction().map_err(uia_err)?;
                        delivery = "legacy_iaccessible";
                    } else {
                        use windows::Win32::{Foundation::WPARAM, UI::WindowsAndMessaging::*};
                        let win_h = scoped_hwnd.ok_or_else(|| {
                            err_val("Invoke unavailable. Try action='select'/'toggle'/'expand' or desktop_click.")
                        })?;
                        let h = el.CurrentNativeWindowHandle().map_err(uia_err)?;
                        let mut class = [0u16; 64];
                        let n = GetClassNameW(h, &mut class).max(0) as usize;
                        if el.CurrentControlType().ok() != Some(UIA_ButtonControlTypeId)
                            || GetAncestor(h, GA_ROOT) != win_h
                            || !String::from_utf16_lossy(&class[..n]).eq_ignore_ascii_case("Button")
                        {
                            return Err(err_val(
                                "Control does not support Invoke or LegacyIAccessible default action. Try action='select', 'toggle', 'expand', or use desktop_click(reveal=true).",
                            ));
                        }
                        check()?;
                        mark_dispatched();
                        if SendMessageTimeoutW(
                            h,
                            BM_CLICK,
                            WPARAM(0),
                            LPARAM(0),
                            SMTO_ABORTIFHUNG,
                            500,
                            None,
                        )
                        .0 == 0
                        {
                            return Err(err_val(
                                "Button message outcome unknown. Inspect before repeating.",
                            ));
                        }
                        delivery = "button_message";
                    }
                    false
                }
                "select" => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                            UIA_SelectionItemPatternId,
                        )
                        .map_err(uia_err)?;
                    check()?;
                    mark_dispatched();
                    p.Select().map_err(uia_err)?;
                    p.CurrentIsSelected().is_ok_and(|b| b.as_bool())
                }
                "toggle" => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .map_err(uia_err)?;
                    let before = p.CurrentToggleState().map_err(uia_err)?;
                    check()?;
                    mark_dispatched();
                    p.Toggle().map_err(uia_err)?;
                    let after = p.CurrentToggleState().ok();
                    if let Some(st) = after {
                        extra.insert("toggle_state".into(), json!(toggle_state_name(st)));
                    }
                    after.is_some_and(|s| s != before)
                }
                "set_value" => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .map_err(uia_err)?;
                    let v = a_worker["value"]
                        .as_str()
                        .filter(|s| s.chars().count() <= MAX_TYPED_CHARS)
                        .ok_or_else(|| err_val("Invalid value"))?;
                    check()?;
                    mark_dispatched();
                    p.SetValue(&v.into()).map_err(uia_err)?;
                    p.CurrentValue().is_ok_and(|s| s.to_string() == v)
                }
                "get_value" => {
                    let value = if let Ok(p) =
                        el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        && let Ok(val) = p.CurrentValue()
                    {
                        val.to_string()
                    } else if let Ok(p) = el
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        )
                        && let Ok(val) = p.CurrentValue()
                    {
                        val.to_string()
                    } else {
                        el.CurrentName().map(|b| b.to_string()).unwrap_or_default()
                    };
                    extra.insert("value".into(), json!(value));
                    extra.insert(
                        "name".into(),
                        json!(el.CurrentName().map(|b| b.to_string()).unwrap_or_default()),
                    );
                    extra.insert(
                        "control_type".into(),
                        json!(
                            el.CurrentControlType()
                                .map(control_type_name)
                                .unwrap_or("Control")
                        ),
                    );
                    true
                }
                "expand" => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                            UIA_ExpandCollapsePatternId,
                        )
                        .map_err(uia_err)?;
                    check()?;
                    mark_dispatched();
                    p.Expand().map_err(uia_err)?;
                    let state = p.CurrentExpandCollapseState().ok();
                    if let Some(st) = state {
                        let st_name = expand_state_name(st);
                        extra.insert("expand_state".into(), json!(st_name));
                        extra.insert("expand_collapse_state".into(), json!(st_name));
                    }
                    state.is_some_and(|s| s != ExpandCollapseState_Collapsed)
                }
                "collapse" => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                            UIA_ExpandCollapsePatternId,
                        )
                        .map_err(uia_err)?;
                    check()?;
                    mark_dispatched();
                    p.Collapse().map_err(uia_err)?;
                    let state = p.CurrentExpandCollapseState().ok();
                    if let Some(st) = state {
                        let st_name = expand_state_name(st);
                        extra.insert("expand_state".into(), json!(st_name));
                        extra.insert("expand_collapse_state".into(), json!(st_name));
                    }
                    state.is_some_and(|s| s == ExpandCollapseState_Collapsed)
                }
                "scroll_into_view" => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(
                            UIA_ScrollItemPatternId,
                        )
                        .map_err(uia_err)?;
                    check()?;
                    mark_dispatched();
                    p.ScrollIntoView().map_err(uia_err)?;
                    scrolled_into_view = true;
                    std::thread::sleep(Duration::from_millis(35));
                    if let Ok(r) = el.CurrentBoundingRectangle() {
                        let w = r.right - r.left;
                        let h = r.bottom - r.top;
                        if w > 0 && h > 0 {
                            extra.insert("rect".into(), json!([r.left, r.top, w, h]));
                            extra.insert("click_x".into(), json!(r.left + w / 2));
                            extra.insert("click_y".into(), json!(r.top + h / 2));
                        }
                    }
                    !el.CurrentIsOffscreen().is_ok_and(|b| b.as_bool())
                }
                "window_state" => {
                    let raw_val = a_worker["value"].as_str().ok_or_else(|| {
                        err_val("action='window_state' requires value ('normal', 'maximized', or 'minimized').")
                    })?;
                    let target_state = parse_window_visual_state(raw_val).map_err(err_val)?;
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationWindowPattern>(UIA_WindowPatternId)
                        .map_err(uia_err)?;
                    check()?;
                    mark_dispatched();
                    p.SetWindowVisualState(target_state).map_err(uia_err)?;
                    std::thread::sleep(Duration::from_millis(25));
                    let after = p.CurrentWindowVisualState().ok();
                    if let Some(st) = after {
                        extra.insert(
                            "window_visual_state".into(),
                            json!(window_visual_state_name(st)),
                        );
                    }
                    after == Some(target_state)
                }
                "resize" => {
                    let (w, h) = parse_resize_dims(a_worker).map_err(err_val)?;
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationTransformPattern>(
                            UIA_TransformPatternId,
                        )
                        .map_err(uia_err)?;
                    let can_resize = p.CurrentCanResize().map_err(uia_err)?.as_bool();
                    if !can_resize {
                        return Err(err_val(
                            "Target control or window does not support resizing (CurrentCanResize=false).",
                        ));
                    }
                    check()?;
                    p.Resize(w, h).map_err(uia_err)?;
                    extra.insert("width".into(), json!(w));
                    extra.insert("height".into(), json!(h));
                    if let Ok(r) = el.CurrentBoundingRectangle() {
                        let bw = (r.right - r.left).max(0);
                        let bh = (r.bottom - r.top).max(0);
                        extra.insert("rect".into(), json!([r.left, r.top, bw, bh]));
                        (f64::from(bw) - w).abs() <= 24.0 && (f64::from(bh) - h).abs() <= 24.0
                    } else {
                        false
                    }
                }
                "move_element" => {
                    let (tx, ty) = parse_move_coords(a_worker).map_err(err_val)?;
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationTransformPattern>(
                            UIA_TransformPatternId,
                        )
                        .map_err(uia_err)?;
                    let can_move = p.CurrentCanMove().map_err(uia_err)?.as_bool();
                    if !can_move {
                        return Err(err_val(
                            "Target control or window does not support moving (CurrentCanMove=false).",
                        ));
                    }
                    check()?;
                    p.Move(tx, ty).map_err(uia_err)?;
                    extra.insert("move_x".into(), json!(tx));
                    extra.insert("move_y".into(), json!(ty));
                    if let Ok(r) = el.CurrentBoundingRectangle() {
                        let bw = (r.right - r.left).max(0);
                        let bh = (r.bottom - r.top).max(0);
                        extra.insert("rect".into(), json!([r.left, r.top, bw, bh]));
                        (f64::from(r.left) - tx).abs() <= 24.0
                            && (f64::from(r.top) - ty).abs() <= 24.0
                    } else {
                        false
                    }
                }
                _ => return Err(err_val("Unknown action")),
            };

            let mut out = json!({
                "success": true,
                "action": action_worker,
                "delivery": delivery,
                "verification": if verified { "verified" } else { "unknown" },
                "active_window": read_active_window(),
            });
            if scrolled_into_view {
                out["scrolled_into_view"] = json!(true);
            }
            if let Some((bounds, el_name, el_ct)) = visual_meta {
                out["_visual_bounds"] = json!(bounds);
                out["_visual_name"] = json!(el_name);
                out["_visual_control_type"] = json!(el_ct);
            }
            if let Some(obj) = out.as_object_mut() {
                obj.extend(extra);
            }
            Ok(out)
        })();
        if init {
            CoUninitialize();
        }
        result
    }
}

/// Zero-hijack UIA execution for an auto-promoted Set-of-Mark click (confirmation and claim
/// have already been performed by `desktop_click` or `desktop_act`).
pub(crate) async fn execute_mark_uia(
    mark: &crate::control::MarkTarget,
    action: &str,
    frame: &crate::control::Frame,
    bound: Option<&target::Window>,
    expect_text: Option<&str>,
    ctx: &ToolContext,
) -> Result<Value, String> {
    let mut args = json!({
        "action": action,
        "mark": mark.id,
    });
    if let Some(w) = bound {
        args["window_id"] = json!(w.id);
    }
    if let Some(txt) = expect_text {
        args["expect_text"] = json!(txt);
    }
    match run_with_options(args, ctx, false, false, Some(frame.clone())).await {
        Ok(mut out) => {
            out["zero_hijack"] = json!(true);
            out["mark"] = json!(mark.id);
            out["x"] = json!(mark.center[0]);
            out["y"] = json!(mark.center[1]);
            out["control_name"] = json!(mark.name);
            out["control_type"] = json!(mark.control_type);
            Ok(out)
        }
        Err(err_json) => Err(err_json["error"]
            .as_str()
            .unwrap_or("UIA mark action failed")
            .to_string()),
    }
}

// ---------------------------------------------------------------------------
// Enhanced UIA Accessibility Tree Traversal + Structured `show_diff` Cache
// ---------------------------------------------------------------------------

unsafe fn cached_bool_prop_local(
    el: &IUIAutomationElement,
    prop: UIA_PROPERTY_ID,
) -> Option<bool> {
    let v = unsafe { el.GetCachedPropertyValue(prop) }.ok()?;
    bool::try_from(&v).ok()
}

unsafe fn cached_i32_prop_local(el: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> Option<i32> {
    let v = unsafe { el.GetCachedPropertyValue(prop) }.ok()?;
    i32::try_from(&v).ok()
}

unsafe fn cached_string_prop_local(
    el: &IUIAutomationElement,
    prop: UIA_PROPERTY_ID,
) -> Option<String> {
    let v = unsafe { el.GetCachedPropertyValue(prop) }.ok()?;
    BSTR::try_from(&v)
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty())
}

unsafe fn build_enhanced_uia_cache_request(
    automation: &IUIAutomation,
) -> Result<IUIAutomationCacheRequest, String> {
    let req = build_uia_cache_request(automation)?;
    for prop in [
        UIA_IsWindowPatternAvailablePropertyId,
        UIA_IsTransformPatternAvailablePropertyId,
    ] {
        let _ = unsafe { req.AddProperty(prop) };
    }
    Ok(req)
}

unsafe fn read_element_runtime_id(el: &IUIAutomationElement) -> Option<String> {
    let psa = unsafe { el.GetRuntimeId() }.ok()?;
    if psa.is_null() {
        return None;
    }
    let formatted = (|| -> Option<String> {
        if unsafe { SafeArrayGetDim(psa) } != 1 {
            return None;
        }
        if unsafe { SafeArrayGetElemsize(psa) } != std::mem::size_of::<i32>() as u32 {
            return None;
        }
        let lbound = unsafe { SafeArrayGetLBound(psa, 1) }.ok()?;
        let ubound = unsafe { SafeArrayGetUBound(psa, 1) }.ok()?;
        if ubound < lbound {
            return None;
        }
        let len = (ubound - lbound + 1) as usize;
        if len == 0 || len > 64 {
            return None;
        }
        let mut parts = Vec::with_capacity(len);
        for idx in lbound..=ubound {
            let mut val: i32 = 0;
            if unsafe { SafeArrayGetElement(psa, &idx, (&mut val as *mut i32).cast()) }.is_err() {
                return None;
            }
            parts.push(val.to_string());
        }
        Some(parts.join("."))
    })();
    let _ = unsafe { SafeArrayDestroy(psa) };
    formatted.filter(|s| !s.is_empty())
}

/// Compact representation of a single UI Automation control node for JSON serialization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiControlRecord {
    pub depth: usize,
    pub control_type: String,
    pub name: String,
    pub automation_id: String,
    pub value: Option<String>,
    pub runtime_id: Option<String>,
    pub path: String,
    pub rect: Option<[i32; 4]>,
    pub patterns: Vec<String>,
    pub enabled: bool,
    pub offscreen: bool,
    pub focused: bool,
    pub selected: bool,
    pub toggled: Option<String>,
    pub expanded: Option<bool>,
}

/// Serializes a UIA control node compactly, omitting empty/null/default fields (`enabled: true`,
/// `offscreen: false`, `focused: false`, `selected: false`, empty `automation_id`/`value`/
/// `patterns`/`name`, absent `toggled`/`expanded`, and `depth` when `0` or when `runtime_id` is
/// present) while preserving all non-empty attributes, bounds/coords, and `runtime_id`/`path`.
pub fn serialize_ui_control(ctrl: &UiControlRecord) -> Value {
    let mut obj = serde_json::Map::with_capacity(10);
    obj.insert("type".into(), json!(ctrl.control_type));
    if !ctrl.name.is_empty() {
        let short: String = ctrl.name.chars().take(120).collect();
        obj.insert("name".into(), json!(short));
    }
    if !ctrl.enabled {
        obj.insert("enabled".into(), json!(false));
    }
    if let Some(rid) = ctrl.runtime_id.as_deref().filter(|s| !s.is_empty()) {
        obj.insert("runtime_id".into(), json!(rid));
    } else {
        if ctrl.depth > 0 {
            obj.insert("depth".into(), json!(ctrl.depth));
        }
        if !ctrl.path.is_empty() {
            obj.insert("path".into(), json!(ctrl.path));
        }
    }
    if let Some([x, y, w, h]) = ctrl.rect
        && w > 0
        && h > 0
    {
        obj.insert("click_x".into(), json!(x + w / 2));
        obj.insert("click_y".into(), json!(y + h / 2));
        obj.insert("rect".into(), json!([x, y, w, h]));
    }
    let trimmed_id = ctrl.automation_id.trim();
    if !trimmed_id.is_empty() {
        obj.insert("automation_id".into(), json!(trimmed_id));
    }
    if let Some(v) = ctrl.value.as_deref().filter(|s| !s.is_empty()) {
        let short: String = v.chars().take(160).collect();
        obj.insert("value".into(), json!(short));
    }
    if !ctrl.patterns.is_empty() {
        obj.insert("patterns".into(), json!(ctrl.patterns));
    }
    if ctrl.offscreen {
        obj.insert("offscreen".into(), json!(true));
    }
    if ctrl.focused {
        obj.insert("focused".into(), json!(true));
    }
    if ctrl.selected {
        obj.insert("selected".into(), json!(true));
    }
    if let Some(t) = ctrl.toggled.as_deref().filter(|s| !s.is_empty()) {
        if t.eq_ignore_ascii_case("on") || t.eq_ignore_ascii_case("true") {
            obj.insert("toggled".into(), json!(true));
        } else if !t.eq_ignore_ascii_case("off") && !t.eq_ignore_ascii_case("false") {
            obj.insert("toggled".into(), json!(t));
        }
    }
    if let Some(exp) = ctrl.expanded {
        obj.insert("expanded".into(), json!(exp));
    }
    Value::Object(obj)
}

/// Enhanced BFS UI Automation tree walker with:
/// - Canonical advertised `patterns` (including `Invoke`, `SelectionItem`, `Toggle`,
///   `ExpandCollapse`, `Value`, `ScrollItem`, `Window`, `Transform`),
/// - Stable `runtime_id` strings for kept controls, and
/// - Graceful unreadable child handling (`unreadable_children` + `has_unreadable_elements`).
pub(crate) fn inspect_ui_tree_enhanced(
    hwnd: HWND,
    opts: &UiTreeOptions,
    cancel: &AtomicBool,
) -> Value {
    unsafe {
        if hwnd.0.is_null() {
            return json!({ "success": false, "error": "No target window handle available." });
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..len.max(0) as usize]);

        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let did_init = hr.is_ok();
        let mut incomplete = false;
        let mut visited_count = 0usize;
        let mut unreadable_children = 0usize;

        let result = (|| -> Result<Vec<Value>, String> {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("UI Automation COM init failed: {e}"))?;
            let cache_req = build_enhanced_uia_cache_request(&automation)?;
            let mut root = automation
                .ElementFromHandleBuildCache(hwnd, &cache_req)
                .map_err(|e| format!("ElementFromHandle failed: {e}"))?;

            if let Some(root_id) = opts.root_automation_id.as_deref() {
                let cond = automation
                    .CreatePropertyCondition(UIA_AutomationIdPropertyId, &root_id.into())
                    .map_err(|e| format!("CreatePropertyCondition failed: {e}"))?;
                root = root
                    .FindFirstBuildCache(TreeScope_Descendants, &cond, &cache_req)
                    .map_err(|_| format!("No subtree matched root_automation_id '{root_id}'"))?;
            }

            let walker = automation
                .ControlViewWalker()
                .map_err(|e| format!("ControlViewWalker failed: {e}"))?;

            let max_visited = (opts.max_elements * 20).clamp(2000, 6000);
            let mut controls = Vec::with_capacity(opts.max_elements.min(128));
            let mut queue: VecDeque<(IUIAutomationElement, usize, String, String)> = VecDeque::new();
            queue.push_back((root, 0, String::new(), "0".to_string()));

            while let Some((el, depth, parent_name, tree_path)) = queue.pop_front() {
                if cancel.load(Ordering::Acquire) {
                    return Err("UI Automation walk cancelled".into());
                }
                if controls.len() >= opts.max_elements {
                    incomplete = true;
                    break;
                }
                visited_count += 1;
                if visited_count > max_visited {
                    incomplete = true;
                    break;
                }

                let name_res = el.CachedName();
                let ct_res = el.CachedControlType();
                if let (Err(ne), Err(ce)) = (&name_res, &ct_res)
                    && ne.code().is_err()
                    && ce.code().is_err()
                {
                    unreadable_children += 1;
                    continue;
                }

                let name = name_res.map(|b| b.to_string()).unwrap_or_default();
                let auto_id = el
                    .CachedAutomationId()
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                let ct = ct_res.unwrap_or(UIA_CONTROLTYPE_ID(0));
                let ct_name = control_type_name(ct);
                let enabled = el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
                let is_offscreen = el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
                let is_password = el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);
                let has_focus = el
                    .CachedHasKeyboardFocus()
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                let rect = el.CachedBoundingRectangle().unwrap_or_default();
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;

                let has_invoke =
                    cached_bool_prop_local(&el, UIA_IsInvokePatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_select =
                    cached_bool_prop_local(&el, UIA_IsSelectionItemPatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_toggle =
                    cached_bool_prop_local(&el, UIA_IsTogglePatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_expand =
                    cached_bool_prop_local(&el, UIA_IsExpandCollapsePatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_value =
                    cached_bool_prop_local(&el, UIA_IsValuePatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_scroll =
                    cached_bool_prop_local(&el, UIA_IsScrollItemPatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_window =
                    cached_bool_prop_local(&el, UIA_IsWindowPatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_transform =
                    cached_bool_prop_local(&el, UIA_IsTransformPatternAvailablePropertyId)
                        .unwrap_or(false);

                let has_interactive_pattern =
                    has_invoke || has_select || has_toggle || has_expand || has_value;

                let value = if is_password || !has_value {
                    None
                } else {
                    cached_string_prop_local(&el, UIA_ValueValuePropertyId)
                };

                if should_keep_control(
                    opts,
                    ct_name,
                    &name,
                    &auto_id,
                    value.as_deref(),
                    &parent_name,
                    has_interactive_pattern,
                    is_offscreen,
                    w,
                    h,
                ) {
                    let mut patterns: Vec<String> = Vec::new();
                    if has_invoke {
                        patterns.push("Invoke".into());
                    }
                    if has_select {
                        patterns.push("SelectionItem".into());
                    }
                    if has_toggle {
                        patterns.push("Toggle".into());
                    }
                    if has_expand {
                        patterns.push("ExpandCollapse".into());
                    }
                    if has_value {
                        patterns.push("Value".into());
                    }
                    if has_scroll {
                        patterns.push("ScrollItem".into());
                    }
                    if has_window {
                        patterns.push("Window".into());
                    }
                    if has_transform {
                        patterns.push("Transform".into());
                    }

                    let selected = has_select
                        && cached_bool_prop_local(&el, UIA_SelectionItemIsSelectedPropertyId)
                            == Some(true);
                    let toggled = if has_toggle
                        && let Some(raw_t) =
                            cached_i32_prop_local(&el, UIA_ToggleToggleStatePropertyId)
                    {
                        let st = ToggleState(raw_t);
                        if st == ToggleState_On {
                            Some("on".into())
                        } else if st == ToggleState_Indeterminate {
                            Some("indeterminate".into())
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let expanded = if has_expand
                        && let Some(raw_e) = cached_i32_prop_local(
                            &el,
                            UIA_ExpandCollapseExpandCollapseStatePropertyId,
                        )
                    {
                        let st = ExpandCollapseState(raw_e);
                        if st == ExpandCollapseState_Expanded
                            || st == ExpandCollapseState_PartiallyExpanded
                        {
                            Some(true)
                        } else if st == ExpandCollapseState_Collapsed {
                            Some(false)
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let item = serialize_ui_control(&UiControlRecord {
                        depth,
                        control_type: ct_name.to_string(),
                        name: name.clone(),
                        automation_id: auto_id,
                        value,
                        runtime_id: read_element_runtime_id(&el),
                        path: tree_path.clone(),
                        rect: (w > 0 && h > 0).then_some([rect.left, rect.top, w, h]),
                        patterns,
                        enabled,
                        offscreen: is_offscreen,
                        focused: has_focus,
                        selected,
                        toggled,
                        expanded,
                    });

                    controls.push(item);
                    if controls.len() >= opts.max_elements {
                        incomplete = true;
                        break;
                    }
                }

                if depth >= opts.max_depth {
                    if !incomplete {
                        match walker.GetFirstChildElement(&el) {
                            Ok(_) => incomplete = true,
                            Err(e) if e.code().is_err() => unreadable_children += 1,
                            Err(_) => {}
                        }
                    }
                    continue;
                }

                match walker.GetFirstChildElementBuildCache(&el, &cache_req) {
                    Ok(mut child) => {
                        let mut child_idx = 0usize;
                        loop {
                            if cancel.load(Ordering::Acquire) {
                                return Err("UI Automation walk cancelled".into());
                            }
                            let child_path = format!("{tree_path}.{child_idx}");
                            child_idx += 1;
                            queue.push_back((child.clone(), depth + 1, name.clone(), child_path));
                            match walker.GetNextSiblingElementBuildCache(&child, &cache_req) {
                                Ok(next) => child = next,
                                Err(e) => {
                                    if e.code().is_err() {
                                        unreadable_children += 1;
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if e.code().is_err() {
                            unreadable_children += 1;
                        }
                    }
                }
            }
            Ok(controls)
        })();

        if did_init {
            CoUninitialize();
        }
        match result {
            Ok(controls) => {
                let is_truncated = incomplete || controls.len() >= opts.max_elements;
                let mut out = json!({
                    "success": true,
                    "screen_width": GetSystemMetrics(SM_CXSCREEN),
                    "screen_height": GetSystemMetrics(SM_CYSCREEN),
                    "control_count": controls.len(),
                    "visited_count": visited_count,
                    "controls": controls,
                });
                if !title.is_empty() {
                    out["window_title"] = json!(title);
                }
                if is_truncated {
                    out["truncated"] = json!(true);
                }
                if unreadable_children > 0 {
                    out["has_unreadable_elements"] = json!(true);
                    out["unreadable_children"] = json!(unreadable_children);
                }
                out
            }
            Err(e) => json!({ "success": false, "error": e }),
        }
    }
}

/// Compact summary of a single UIA node used for structured incremental `show_diff` comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiaNodeSummary {
    pub key: String,
    pub runtime_id: Option<String>,
    pub control_type: String,
    pub automation_id: String,
    pub name: String,
    pub value: Option<String>,
    pub enabled: bool,
    pub focused: bool,
    pub toggle_state: Option<String>,
    pub expand_state: Option<String>,
    pub bounds: Option<[i32; 4]>,
    pub patterns: Vec<String>,
}

/// Insertion-order-preserving map of UIA node summaries keyed by stable RuntimeId or fallback key.
#[derive(Clone, Debug, Default)]
pub struct OrderedNodeMap {
    entries: Vec<(String, UiaNodeSummary)>,
    index: HashMap<String, usize>,
}

impl OrderedNodeMap {
    pub fn insert(&mut self, key: String, summary: UiaNodeSummary) {
        if let Some(&idx) = self.index.get(&key) {
            self.entries[idx].1 = summary;
        } else {
            let idx = self.entries.len();
            self.index.insert(key.clone(), idx);
            self.entries.push((key, summary));
        }
    }

    pub fn get(&self, key: &str) -> Option<&UiaNodeSummary> {
        self.index.get(key).map(|&idx| &self.entries[idx].1)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &UiaNodeSummary)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct CachedUiaSnapshot {
    pub options_fingerprint: String,
    pub captured_at: Instant,
    #[allow(dead_code)]
    pub serialized_len: usize,
    pub incomplete: bool,
    pub nodes: OrderedNodeMap,
}

static UIA_DIFF_CACHE: OnceLock<Mutex<HashMap<u64, CachedUiaSnapshot>>> = OnceLock::new();

fn uia_diff_cache() -> &'static Mutex<HashMap<u64, CachedUiaSnapshot>> {
    UIA_DIFF_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn round_uia_bounds(rect: [i32; 4]) -> [i32; 4] {
    let step = f64::from(UIA_BOUNDS_ROUND_STEP);
    let r = |v: i32| ((f64::from(v) / step).round() as i32) * UIA_BOUNDS_ROUND_STEP;
    [r(rect[0]), r(rect[1]), r(rect[2]), r(rect[3])]
}

pub fn clear_uia_diff_cache_for_hwnd(hwnd: u64) {
    let mut guard = uia_diff_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.remove(&hwnd);
}

fn insert_bounded_uia_snapshot(
    cache: &mut HashMap<u64, CachedUiaSnapshot>,
    hwnd: u64,
    snapshot: CachedUiaSnapshot,
) {
    if !cache.contains_key(&hwnd) && cache.len() >= UIA_DIFF_CACHE_MAX_HWNDS {
        if let Some(oldest_hwnd) = cache
            .iter()
            .min_by_key(|(_, snap)| snap.captured_at)
            .map(|(&h, _)| h)
        {
            cache.remove(&oldest_hwnd);
        }
    }
    cache.insert(hwnd, snapshot);
}

pub fn extract_node_summaries(tree: &Value) -> OrderedNodeMap {
    let mut map = OrderedNodeMap::default();
    let Some(controls) = tree.get("controls").and_then(Value::as_array) else {
        return map;
    };
    let mut key_counts: HashMap<String, usize> = HashMap::new();
    for c in controls {
        let runtime_id = c["runtime_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let control_type = c["type"].as_str().unwrap_or("Control").to_string();
        let automation_id = c["automation_id"].as_str().unwrap_or("").trim().to_string();
        let name = c["name"].as_str().unwrap_or("").to_string();
        let depth = c["depth"].as_u64().unwrap_or(0);
        let path = c["path"].as_str().unwrap_or("").trim();

        let base_key = if let Some(ref rid) = runtime_id {
            format!("rid:{rid}")
        } else if !automation_id.is_empty() {
            format!("aid:d{depth}|{control_type}|{automation_id}")
        } else if !path.is_empty() {
            format!("path:{path}|{control_type}")
        } else {
            format!("node:d{depth}|{control_type}|{name}")
        };
        let occ = key_counts.entry(base_key.clone()).or_insert(0);
        let key = if *occ == 0 {
            base_key
        } else {
            format!("{base_key}#{}", *occ)
        };
        *occ += 1;

        let patterns: Vec<String> = c
            .get("patterns")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let has_toggle_pat = patterns
            .iter()
            .any(|p| p.eq_ignore_ascii_case("toggle"));

        let toggle_state = if let Some(ts) = c.get("toggle_state").and_then(Value::as_str) {
            Some(ts.to_string())
        } else {
            match c.get("toggled") {
                Some(Value::Bool(true)) => Some("on".to_string()),
                Some(Value::Bool(false)) => Some("off".to_string()),
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                _ if has_toggle_pat => Some("off".to_string()),
                _ => None,
            }
        };

        let expand_state = if let Some(es) = c
            .get("expand_state")
            .or_else(|| c.get("expand_collapse_state"))
            .and_then(Value::as_str)
        {
            Some(es.to_string())
        } else {
            match c.get("expanded") {
                Some(Value::Bool(true)) => Some("expanded".to_string()),
                Some(Value::Bool(false)) => Some("collapsed".to_string()),
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            }
        };

        let bounds = c
            .get("rect")
            .or_else(|| c.get("bounds"))
            .and_then(Value::as_array)
            .filter(|arr| arr.len() == 4)
            .and_then(|arr| {
                Some(round_uia_bounds([
                    arr[0].as_i64()? as i32,
                    arr[1].as_i64()? as i32,
                    arr[2].as_i64()? as i32,
                    arr[3].as_i64()? as i32,
                ]))
            });

        let summary = UiaNodeSummary {
            key: key.clone(),
            runtime_id,
            control_type,
            automation_id,
            name,
            value: c["value"].as_str().map(str::to_string),
            enabled: c["enabled"].as_bool().unwrap_or(true),
            focused: c["focused"].as_bool().unwrap_or(false),
            toggle_state,
            expand_state,
            bounds,
            patterns,
        };
        map.insert(key, summary);
    }
    map
}

fn node_summary_added_json(node: &UiaNodeSummary) -> Value {
    let mut item = json!({
        "key": node.key,
        "type": node.control_type,
    });
    if !node.name.is_empty() {
        item["name"] = json!(node.name);
    }
    if !node.enabled {
        item["enabled"] = json!(false);
    }
    if !node.automation_id.is_empty() {
        item["automation_id"] = json!(node.automation_id);
    }
    if let Some(v) = node.value.as_deref().filter(|s| !s.is_empty()) {
        item["value"] = json!(v);
    }
    if node.focused {
        item["focused"] = json!(true);
    }
    if let Some(ts) = &node.toggle_state {
        item["toggle_state"] = json!(ts);
    }
    if let Some(es) = &node.expand_state {
        item["expand_state"] = json!(es);
    }
    if let Some(b) = node.bounds {
        item["bounds"] = json!(b);
    }
    if !node.patterns.is_empty() {
        item["patterns"] = json!(node.patterns);
    }
    item
}

fn node_summary_removed_json(node: &UiaNodeSummary) -> Value {
    let mut item = json!({
        "key": node.key,
        "type": node.control_type,
        "name": node.name,
    });
    if !node.automation_id.is_empty() {
        item["automation_id"] = json!(node.automation_id);
    }
    item
}

fn copy_tree_envelope_fields(src: &Value, dst: &mut Value) {
    for field in [
        "window_id",
        "window_title",
        "window_state",
        "elevated",
        "via_elevated_broker",
    ] {
        if let Some(val) = src.get(field) {
            dst[field] = val.clone();
        }
    }
}

/// Computes a compact structured UIA diff against the cached per-HWND baseline when `show_diff` is
/// `true`, or stores the fresh baseline and returns the full tree when `show_diff` is `false`.
pub fn compute_or_cache_uia_diff(
    hwnd: u64,
    options_fingerprint: &str,
    mut full_tree: Value,
    show_diff: bool,
) -> Value {
    if full_tree["success"] != true {
        return full_tree;
    }

    let has_unreadable = full_tree["has_unreadable_elements"] == true;
    let truncated = full_tree["truncated"] == true;
    let incomplete = has_unreadable || truncated;
    let nodes = extract_node_summaries(&full_tree);
    let full_serialized_len = serde_json::to_string(&full_tree)
        .map(|s| s.len())
        .unwrap_or(0);

    let next_snapshot = CachedUiaSnapshot {
        options_fingerprint: options_fingerprint.to_string(),
        captured_at: Instant::now(),
        serialized_len: full_serialized_len,
        incomplete,
        nodes,
    };

    let prev = {
        let mut cache = uia_diff_cache().lock().unwrap_or_else(|e| e.into_inner());
        let prev = if show_diff {
            cache.get(&hwnd).cloned()
        } else {
            None
        };
        insert_bounded_uia_snapshot(&mut cache, hwnd, next_snapshot.clone());
        prev
    };

    if !show_diff {
        return full_tree;
    }

    let Some(prev) = prev else {
        full_tree["diff_mode"] = json!("full_baseline");
        full_tree["hwnd"] = json!(hwnd);
        return full_tree;
    };

    if prev.options_fingerprint != options_fingerprint || prev.incomplete || incomplete {
        full_tree["diff_mode"] = json!("full_baseline");
        full_tree["hwnd"] = json!(hwnd);
        return full_tree;
    }

    let mut added: Vec<Value> = Vec::new();
    let mut removed: Vec<Value> = Vec::new();
    let mut changed: Vec<Value> = Vec::new();

    for (key, curr) in next_snapshot.nodes.iter() {
        match prev.nodes.get(key) {
            None => added.push(node_summary_added_json(curr)),
            Some(old) => {
                let mut delta_fields = serde_json::Map::new();
                if old.name != curr.name {
                    delta_fields.insert("name".into(), json!({"from": old.name, "to": curr.name}));
                }
                if old.value != curr.value {
                    delta_fields
                        .insert("value".into(), json!({"from": old.value, "to": curr.value}));
                }
                if old.enabled != curr.enabled {
                    delta_fields.insert(
                        "enabled".into(),
                        json!({"from": old.enabled, "to": curr.enabled}),
                    );
                }
                if old.focused != curr.focused {
                    delta_fields.insert(
                        "focused".into(),
                        json!({"from": old.focused, "to": curr.focused}),
                    );
                }
                if old.toggle_state != curr.toggle_state {
                    delta_fields.insert(
                        "toggle_state".into(),
                        json!({"from": old.toggle_state, "to": curr.toggle_state}),
                    );
                }
                if old.expand_state != curr.expand_state {
                    delta_fields.insert(
                        "expand_state".into(),
                        json!({"from": old.expand_state, "to": curr.expand_state}),
                    );
                }
                if old.bounds != curr.bounds {
                    delta_fields.insert(
                        "bounds".into(),
                        json!({"from": old.bounds, "to": curr.bounds}),
                    );
                }
                if !delta_fields.is_empty() {
                    let mut entry = json!({
                        "key": key,
                        "type": curr.control_type,
                        "name": curr.name,
                        "changes": Value::Object(delta_fields),
                    });
                    if !curr.automation_id.is_empty() {
                        entry["automation_id"] = json!(curr.automation_id);
                    }
                    changed.push(entry);
                }
            }
        }
    }

    for (key, old) in prev.nodes.iter() {
        if !next_snapshot.nodes.contains_key(key) {
            removed.push(node_summary_removed_json(old));
        }
    }

    let total_changes = added.len() + removed.len() + changed.len();
    if total_changes == 0 {
        let mut out = json!({
            "success": true,
            "diff_mode": "unchanged",
            "summary": "No UIA changes since last observation.",
            "hwnd": hwnd,
        });
        copy_tree_envelope_fields(&full_tree, &mut out);
        return out;
    }

    if total_changes > UIA_DIFF_MAX_CHANGES {
        full_tree["diff_mode"] = json!("full_diff_too_large");
        full_tree["summary"] = json!("Diff too large. Showing current tree instead.");
        full_tree["total_changes"] = json!(total_changes);
        full_tree["hwnd"] = json!(hwnd);
        return full_tree;
    }

    let summary = format!(
        "UIA diff: +{} added, -{} removed, ~{} changed.",
        added.len(),
        removed.len(),
        changed.len()
    );
    let mut diff_out = json!({
        "success": true,
        "diff_mode": "diff",
        "hwnd": hwnd,
        "added": added,
        "removed": removed,
        "changed": changed,
        "total_changes": total_changes,
        "summary": summary,
    });
    copy_tree_envelope_fields(&full_tree, &mut diff_out);

    let diff_len = serde_json::to_string(&diff_out)
        .map(|s| s.len())
        .unwrap_or(usize::MAX);
    if diff_len >= full_serialized_len {
        full_tree["diff_mode"] = json!("full_diff_too_large");
        full_tree["summary"] = json!("Diff too large. Showing current tree instead.");
        full_tree["total_changes"] = json!(total_changes);
        full_tree["hwnd"] = json!(hwnd);
        return full_tree;
    }

    diff_out
}

/// Reads the UIA tree for `win` with explicit `show_diff` control.
/// Existing `target::read(win, a, remember)` delegates with `show_diff = a["show_diff"].as_bool().unwrap_or(false)`.
#[allow(dead_code)]
pub(crate) async fn read_ui_tree_with_diff(
    win: &target::Window,
    a: &Value,
    remember: bool,
    show_diff: bool,
) -> Result<Value, String> {
    target::read_with_diff(win, a, remember, show_diff).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_tree(controls: Vec<Value>, truncated: bool, has_unreadable: bool) -> Value {
        json!({
            "success": true,
            "window_id": "w-test",
            "window_title": "Test App",
            "window_state": "visible",
            "control_count": controls.len(),
            "visited_count": controls.len(),
            "truncated": truncated,
            "has_unreadable_elements": has_unreadable,
            "controls": controls,
        })
    }

    fn mk_ctrl(
        rid: &str,
        ct: &str,
        name: &str,
        value: Option<&str>,
        enabled: bool,
        focused: bool,
        rect: [i32; 4],
    ) -> Value {
        let mut c = json!({
            "depth": 2,
            "runtime_id": rid,
            "type": ct,
            "name": name,
            "enabled": enabled,
            "rect": rect,
            "patterns": ["Invoke"],
        });
        if let Some(v) = value {
            c["value"] = json!(v);
        }
        if focused {
            c["focused"] = json!(true);
        }
        c
    }

    #[test]
    fn expanded_uia_action_parsing_and_validation() {
        for valid in [
            "invoke",
            "focus",
            "select",
            "toggle",
            "set_value",
            "get_value",
            "expand",
            "collapse",
            "scroll_into_view",
            "window_state",
            "resize",
            "move_element",
            "  WINDOW_STATE ",
        ] {
            assert!(parse_ui_action_name(valid).is_ok(), "expected '{valid}' ok");
        }
        assert!(parse_ui_action_name("teleport").is_err());

        assert_eq!(
            parse_window_visual_state("normal").unwrap(),
            WindowVisualState_Normal
        );
        assert_eq!(
            parse_window_visual_state("MAXIMIZED").unwrap(),
            WindowVisualState_Maximized
        );
        assert_eq!(
            parse_window_visual_state("minimized").unwrap(),
            WindowVisualState_Minimized
        );
        assert!(parse_window_visual_state("fullscreen").is_err());
        assert_eq!(window_visual_state_name(WindowVisualState_Normal), "normal");
        assert_eq!(
            window_visual_state_name(WindowVisualState_Maximized),
            "maximized"
        );
        assert_eq!(
            window_visual_state_name(WindowVisualState_Minimized),
            "minimized"
        );

        // Validate resize dims
        assert_eq!(
            parse_resize_dims(&json!({"width": 800, "height": 600.5})).unwrap(),
            (800.0, 600.5)
        );
        assert!(parse_resize_dims(&json!({"width": 0, "height": 600})).is_err());
        assert!(parse_resize_dims(&json!({"width": -10, "height": 600})).is_err());
        assert!(parse_resize_dims(&json!({"width": 800})).is_err());

        // Validate move_element coords (move_x/move_y preferred, falls back to x/y)
        assert_eq!(
            parse_move_coords(&json!({"move_x": 120.5, "move_y": -40.0})).unwrap(),
            (120.5, -40.0)
        );
        assert_eq!(
            parse_move_coords(&json!({"x": 300, "y": 400})).unwrap(),
            (300.0, 400.0)
        );
        assert!(parse_move_coords(&json!({"x": 300})).is_err());

        // Upfront action arg validator catches invalid params for new actions.
        assert_eq!(
            validate_ui_action_args(&json!({"action": "window_state", "value": "maximized"}))
                .unwrap(),
            "window_state"
        );
        assert!(validate_ui_action_args(&json!({"action": "window_state"})).is_err());
        assert!(
            validate_ui_action_args(&json!({"action": "window_state", "value": "bogus"})).is_err()
        );
        assert_eq!(
            validate_ui_action_args(&json!({"action": "resize", "width": 640, "height": 480}))
                .unwrap(),
            "resize"
        );
        assert!(validate_ui_action_args(&json!({"action": "resize", "width": 640})).is_err());
        assert_eq!(
            validate_ui_action_args(&json!({"action": "move_element", "move_x": 10, "move_y": 20}))
                .unwrap(),
            "move_element"
        );
        assert!(validate_ui_action_args(&json!({"action": "move_element"})).is_err());

        // UiActionRequest serializes extended fields cleanly.
        let req = UiActionRequest {
            action: "resize".into(),
            window_id: Some("w1".into()),
            width: Some(1024.0),
            height: Some(768.0),
            move_x: Some(50.0),
            move_y: Some(60.0),
            ..Default::default()
        };
        let args = req.to_args();
        assert_eq!(args["action"], "resize");
        assert_eq!(args["window_id"], "w1");
        assert_eq!(args["width"], 1024.0);
        assert_eq!(args["height"], 768.0);
        assert_eq!(args["move_x"], 50.0);
        assert_eq!(args["move_y"], 60.0);
    }

    #[test]
    fn uia_diff_baseline_unchanged_and_added_removed_changed() {
        let hwnd = 0xAA01_0001u64;
        clear_uia_diff_cache_for_hwnd(hwnd);

        // Build a realistically sized tree so compact diff is strictly smaller than full tree.
        let mut base_controls: Vec<Value> = (0..12)
            .map(|i| {
                mk_ctrl(
                    &format!("42.1.{i}"),
                    "Button",
                    &format!("Navigation Action Item {i}"),
                    None,
                    true,
                    false,
                    [20, 40 + i * 36, 180, 30],
                )
            })
            .collect();
        let mut chk = mk_ctrl(
            "42.1.99",
            "CheckBox",
            "Dark Mode",
            None,
            true,
            false,
            [20, 500, 140, 28],
        );
        chk["patterns"] = json!(["Toggle"]);
        base_controls.push(chk);

        let mut tree_item = mk_ctrl(
            "42.1.100",
            "TreeItem",
            "Advanced",
            None,
            true,
            false,
            [20, 540, 140, 28],
        );
        tree_item["patterns"] = json!(["ExpandCollapse"]);
        tree_item["expanded"] = json!(false);
        base_controls.push(tree_item);

        // 1. First show_diff=true call has no baseline -> full_baseline.
        let base_tree = mk_tree(base_controls.clone(), false, false);
        let first = compute_or_cache_uia_diff(hwnd, "fp1", base_tree.clone(), true);
        assert_eq!(first["diff_mode"], "full_baseline");
        assert!(first["controls"].is_array());

        // 2. Identical tree (plus 1px jitter within rounding quantum) -> unchanged.
        let mut jittered = base_controls.clone();
        jittered[0]["rect"] = json!([21, 40, 180, 30]);
        let unchanged = compute_or_cache_uia_diff(
            hwnd,
            "fp1",
            mk_tree(jittered, false, false),
            true,
        );
        assert_eq!(unchanged["diff_mode"], "unchanged");
        assert_eq!(
            unchanged["summary"],
            "No UIA changes since last observation."
        );
        assert_eq!(unchanged["hwnd"], hwnd);
        assert!(unchanged.get("controls").is_none());

        // 3. Modify checkbox toggle_state, tree expand_state, remove item 1, add a new Edit.
        let mut next_controls = base_controls.clone();
        next_controls.remove(1); // remove "42.1.1"
        next_controls[11]["toggled"] = json!(true); // checkbox ("42.1.99") off -> on
        next_controls[12]["expanded"] = json!(true); // tree ("42.1.100") collapsed -> expanded
        next_controls[0]["focused"] = json!(true); // button 0 focused
        next_controls.push(mk_ctrl(
            "42.1.200",
            "Edit",
            "Search Box",
            Some("hello"),
            true,
            false,
            [220, 40, 200, 28],
        ));

        let diff = compute_or_cache_uia_diff(
            hwnd,
            "fp1",
            mk_tree(next_controls.clone(), false, false),
            true,
        );
        assert_eq!(diff["diff_mode"], "diff", "{diff}");
        assert_eq!(diff["added"].as_array().unwrap().len(), 1);
        assert_eq!(diff["added"][0]["name"], "Search Box");
        assert_eq!(diff["removed"].as_array().unwrap().len(), 1);
        assert_eq!(diff["removed"][0]["key"], "rid:42.1.1");
        let changed = diff["changed"].as_array().unwrap();
        assert_eq!(changed.len(), 3, "{diff}");
        assert!(changed.iter().any(|c| {
            c["key"] == "rid:42.1.99"
                && c["changes"]["toggle_state"]["from"] == "off"
                && c["changes"]["toggle_state"]["to"] == "on"
        }));
        assert!(changed.iter().any(|c| {
            c["key"] == "rid:42.1.100"
                && c["changes"]["expand_state"]["from"] == "collapsed"
                && c["changes"]["expand_state"]["to"] == "expanded"
        }));
        assert!(changed.iter().any(|c| {
            c["key"] == "rid:42.1.0"
                && c["changes"]["focused"]["from"] == false
                && c["changes"]["focused"]["to"] == true
        }));

        // 4. Changing options_fingerprint resets to full_baseline.
        let fp_changed = compute_or_cache_uia_diff(
            hwnd,
            "fp2",
            mk_tree(next_controls.clone(), false, false),
            true,
        );
        assert_eq!(fp_changed["diff_mode"], "full_baseline");

        // 5. has_unreadable_elements or truncated forces full_baseline.
        let unreadable = compute_or_cache_uia_diff(
            hwnd,
            "fp2",
            mk_tree(next_controls.clone(), false, true),
            true,
        );
        assert_eq!(unreadable["diff_mode"], "full_baseline");

        clear_uia_diff_cache_for_hwnd(hwnd);
    }

    #[test]
    fn uia_diff_overflow_and_size_threshold_fallback_to_full_tree() {
        let hwnd_over = 0xAA02_0001u64;
        clear_uia_diff_cache_for_hwnd(hwnd_over);

        // Seed baseline with 60 controls.
        let base_60: Vec<Value> = (0..60)
            .map(|i| {
                mk_ctrl(
                    &format!("42.2.{i}"),
                    "Button",
                    &format!("Old Row {i}"),
                    None,
                    true,
                    false,
                    [10, i * 24, 120, 20],
                )
            })
            .collect();
        let _ = compute_or_cache_uia_diff(hwnd_over, "fp", mk_tree(base_60, false, false), false);

        // Change 55 controls (> UIA_DIFF_MAX_CHANGES = 50) -> full_diff_too_large.
        let next_60: Vec<Value> = (0..60)
            .map(|i| {
                let label = if i < 55 {
                    format!("New Row {i}")
                } else {
                    format!("Old Row {i}")
                };
                mk_ctrl(
                    &format!("42.2.{i}"),
                    "Button",
                    &label,
                    None,
                    true,
                    false,
                    [10, i * 24, 120, 20],
                )
            })
            .collect();
        let overflow =
            compute_or_cache_uia_diff(hwnd_over, "fp", mk_tree(next_60, false, false), true);
        assert_eq!(overflow["diff_mode"], "full_diff_too_large");
        assert_eq!(
            overflow["summary"],
            "Diff too large. Showing current tree instead."
        );
        assert!(overflow["controls"].is_array());
        clear_uia_diff_cache_for_hwnd(hwnd_over);

        // Size-threshold fallback: tiny 1-control tree where changing every property makes diff
        // JSON >= full tree JSON byte length.
        let hwnd_small = 0xAA02_0002u64;
        clear_uia_diff_cache_for_hwnd(hwnd_small);
        let small_a = mk_tree(
            vec![mk_ctrl(
                "42.3.0",
                "Edit",
                "A",
                Some("old"),
                true,
                false,
                [10, 10, 80, 20],
            )],
            false,
            false,
        );
        let _ = compute_or_cache_uia_diff(hwnd_small, "fp", small_a, false);
        let small_b = mk_tree(
            vec![mk_ctrl(
                "42.3.0",
                "Edit",
                "B",
                Some("new"),
                false,
                true,
                [80, 90, 200, 40],
            )],
            false,
            false,
        );
        let too_big = compute_or_cache_uia_diff(hwnd_small, "fp", small_b, true);
        assert_eq!(too_big["diff_mode"], "full_diff_too_large", "{too_big}");
        assert!(too_big["controls"].is_array());
        clear_uia_diff_cache_for_hwnd(hwnd_small);
    }

    #[test]
    fn ordered_node_map_preserves_insertion_order_and_fallback_keys_handle_duplicates() {
        let tree = mk_tree(
            vec![
                json!({"depth": 1, "type": "Button", "name": "Save", "enabled": true}),
                json!({"depth": 1, "type": "Button", "name": "Save", "enabled": true}),
                json!({"depth": 2, "type": "Edit", "name": "Query", "automation_id": "SearchBox", "enabled": true}),
                json!({"depth": 2, "type": "Text", "name": "Status", "path": "0.1.2", "enabled": true}),
            ],
            false,
            false,
        );
        let nodes = extract_node_summaries(&tree);
        assert!(!nodes.is_empty());
        assert_eq!(nodes.len(), 4);
        let keys: Vec<&str> = nodes.iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            vec![
                "node:d1|Button|Save",
                "node:d1|Button|Save#1",
                "aid:d2|Edit|SearchBox",
                "path:0.1.2|Text",
            ]
        );
    }

    #[tokio::test]
    async fn perform_ui_action_extended_validates_before_touching_desktop() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        let bad_resize = UiActionRequest {
            action: "resize".into(),
            width: Some(-5.0),
            height: Some(200.0),
            ..Default::default()
        };
        let err = perform_ui_action_extended(bad_resize, &ctx, false, false, None)
            .await
            .unwrap_err();
        assert_eq!(err["success"], false);
        assert!(err["error"].as_str().unwrap_or("").contains("width"));

        let bad_state = UiActionRequest {
            action: "window_state".into(),
            value: Some("invalid_mode".into()),
            ..Default::default()
        };
        let err2 = perform_ui_action_extended(bad_state, &ctx, false, false, None)
            .await
            .unwrap_err();
        assert_eq!(err2["success"], false);
        assert!(err2["error"].as_str().unwrap_or("").contains("window_state"));
    }

    #[test]
    fn uia_diff_cache_is_bounded_to_max_hwnds() {
        let mut local_cache: HashMap<u64, CachedUiaSnapshot> = HashMap::new();
        for i in 0..(UIA_DIFF_CACHE_MAX_HWNDS + 6) {
            let hwnd = 0xBB00_0000u64 + i as u64;
            let snap = CachedUiaSnapshot {
                options_fingerprint: "fp".into(),
                captured_at: Instant::now() + Duration::from_millis(i as u64),
                serialized_len: 64,
                incomplete: false,
                nodes: OrderedNodeMap::default(),
            };
            insert_bounded_uia_snapshot(&mut local_cache, hwnd, snap);
        }
        assert_eq!(local_cache.len(), UIA_DIFF_CACHE_MAX_HWNDS);
        // Oldest 6 HWNDs (0..6) must have been evicted; newest 16 retained.
        for evicted in 0..6u64 {
            assert!(!local_cache.contains_key(&(0xBB00_0000u64 + evicted)));
        }
        for kept in 6..(UIA_DIFF_CACHE_MAX_HWNDS as u64 + 6) {
            assert!(local_cache.contains_key(&(0xBB00_0000u64 + kept)));
        }
    }

    #[test]
    fn compact_ui_control_serialization_omits_defaults_and_shrinks_50_control_tree() {
        let mut verbose_controls = Vec::with_capacity(50);
        let mut compact_controls = Vec::with_capacity(50);

        for i in 0..50usize {
            let ct = match i % 5 {
                0 => "Button",
                1 => "Edit",
                2 => "CheckBox",
                3 => "TabItem",
                _ => "Text",
            };
            let name = format!("Control {i}");
            let auto_id = if i % 4 == 0 {
                format!("AutoId_{i}")
            } else {
                String::new()
            };
            let value = if i % 10 == 1 {
                Some(format!("val_{i}"))
            } else {
                Some(String::new())
            };
            let patterns: Vec<String> = match ct {
                "Button" => vec!["Invoke".into()],
                "CheckBox" => vec!["Toggle".into()],
                "TabItem" => vec!["SelectionItem".into()],
                "Edit" => vec!["Value".into()],
                _ => Vec::new(),
            };
            let enabled = i != 7;
            let offscreen = i == 19;
            let focused = i == 1;
            let selected = i == 3;
            let toggled = (i == 2).then(|| "on".to_string());
            let expanded = (i == 12).then_some(true);
            let rect = [20 + (i as i32 % 5) * 160, 40 + (i as i32 / 5) * 36, 140, 28];

            let rec = UiControlRecord {
                depth: 3,
                control_type: ct.into(),
                name: name.clone(),
                automation_id: auto_id.clone(),
                value: value.clone(),
                runtime_id: Some(format!("42.1.{i}")),
                path: format!("0.1.{i}"),
                rect: Some(rect),
                patterns: patterns.clone(),
                enabled,
                offscreen,
                focused,
                selected,
                toggled: toggled.clone(),
                expanded,
            };

            // Full/verbose control object emitting every empty/null/default field.
            verbose_controls.push(json!({
                "depth": rec.depth,
                "type": rec.control_type,
                "name": rec.name,
                "automation_id": rec.automation_id,
                "value": rec.value.as_deref().unwrap_or(""),
                "patterns": rec.patterns,
                "enabled": rec.enabled,
                "offscreen": rec.offscreen,
                "focused": rec.focused,
                "selected": rec.selected,
                "toggle_state": rec.toggled,
                "expand_state": rec.expanded,
                "runtime_id": rec.runtime_id,
                "click_x": rect[0] + rect[2] / 2,
                "click_y": rect[1] + rect[3] / 2,
                "rect": rect,
            }));

            compact_controls.push(serialize_ui_control(&rec));
        }

        // Verify omitted defaults vs preserved non-empty/non-default attributes.
        let c0 = &compact_controls[0];
        assert_eq!(c0["type"], "Button");
        assert_eq!(c0["name"], "Control 0");
        assert_eq!(c0["automation_id"], "AutoId_0");
        assert_eq!(c0["runtime_id"], "42.1.0");
        assert_eq!(c0["patterns"], json!(["Invoke"]));
        assert!(c0["click_x"].is_i64() && c0["click_y"].is_i64() && c0["rect"].is_array());
        assert!(c0.get("enabled").is_none(), "enabled=true must be omitted");
        assert!(c0.get("offscreen").is_none(), "offscreen=false must be omitted");
        assert!(c0.get("focused").is_none(), "focused=false must be omitted");
        assert!(c0.get("value").is_none(), "empty value must be omitted");

        // Disabled / offscreen / focused / selected / toggled / value / empty-patterns checks.
        assert_eq!(compact_controls[7]["enabled"], false);
        assert_eq!(compact_controls[19]["offscreen"], true);
        assert_eq!(compact_controls[1]["focused"], true);
        assert_eq!(compact_controls[1]["value"], "val_1");
        assert_eq!(compact_controls[3]["selected"], true);
        assert_eq!(compact_controls[2]["toggled"], true);
        assert_eq!(compact_controls[12]["expanded"], true);
        assert!(compact_controls[9].get("patterns").is_none());
        assert!(compact_controls[9].get("automation_id").is_none());

        // Fallback path preserved when runtime_id is absent.
        let no_rid = serialize_ui_control(&UiControlRecord {
            depth: 2,
            control_type: "Button".into(),
            name: "Fallback".into(),
            path: "0.2.3".into(),
            enabled: true,
            ..Default::default()
        });
        assert_eq!(no_rid["path"], "0.2.3");
        assert_eq!(no_rid["depth"], 2);

        // Consumers (extract_node_summaries & elements_from_ui_tree) decode omitted defaults accurately.
        let compact_tree = json!({
            "success": true,
            "control_count": compact_controls.len(),
            "controls": compact_controls,
        });
        let verbose_tree = json!({
            "success": true,
            "control_count": verbose_controls.len(),
            "controls": verbose_controls,
        });
        let summaries = extract_node_summaries(&compact_tree);
        assert_eq!(summaries.len(), 50);
        assert!(summaries.get("rid:42.1.0").unwrap().enabled);
        assert!(!summaries.get("rid:42.1.7").unwrap().enabled);
        assert!(summaries.get("rid:42.1.1").unwrap().focused);

        let raw_els = crate::som::elements_from_ui_tree(&compact_tree, 0x1000);
        assert_eq!(raw_els.len(), 50);
        assert!(raw_els[0].enabled);
        assert!(!raw_els[7].enabled);

        let verbose_bytes = verbose_tree.to_string().len();
        let compact_bytes = compact_tree.to_string().len();
        let reduction_pct = (1.0 - (compact_bytes as f64 / verbose_bytes as f64)) * 100.0;
        println!(
            "50-control UIA tree: verbose={verbose_bytes} B -> compact={compact_bytes} B ({reduction_pct:.1}% reduction)"
        );
        assert!(
            reduction_pct >= 45.0,
            "expected >=45% reduction on 50-control UIA tree, got {reduction_pct:.1}% ({verbose_bytes} -> {compact_bytes})"
        );
    }
}
