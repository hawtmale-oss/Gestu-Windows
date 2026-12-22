//! Reacquire and execute native UI Automation actions (including off-screen scrolling,
//! flexible matching with ambiguity candidates, LegacyIAccessible fallback, and window reveal).
use super::*;
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use windows::Win32::{
    Foundation::POINT,
    UI::{Accessibility::*, WindowsAndMessaging::GetWindowThreadProcessId},
};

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
            description: "Act on a Windows UI Automation control in window_id, window_title, or process_name (works on covered or scrolled-offscreen controls; auto-scrolls offscreen items; focus restores/reveals the window first). Supports exact or case-insensitive substring match by automation_id, name, and control_type/role, plus index disambiguation.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type": "string"},
                    "window_title": {"type": "string"},
                    "process_name": {"type": "string"},
                    "frame_id": {"type": "string", "description": "Optional frame_id from desktop_observe or desktop_screenshot"},
                    "mark": {"type": "integer", "minimum": 1, "description": "Optional Set-of-Mark ID from desktop_observe"},
                    "automation_id": {"type": "string"},
                    "name": {"type": "string"},
                    "control_type": {"type": "string", "description": "UIA control type filter (e.g. Button, TabItem, ListItem, Edit, CheckBox, TreeItem)"},
                    "role": {"type": "string", "description": "Alias for control_type"},
                    "index": {"type": "integer", "minimum": 0, "description": "0-based disambiguation index when multiple controls match"},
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
                            "scroll_into_view"
                        ]
                    },
                    "value": {"type": "string", "description": "Text value for action='set_value'"},
                    "expect_text": {"type": "string"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                    "coord_space": {"type": "string", "enum": ["screen", "screenshot", "normalized"], "description": "Coordinate space for x/y (default 'screen')"},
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
    let action = a["action"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_val("Missing action"))?
        .to_ascii_lowercase();
    if !matches!(
        action.as_str(),
        "invoke"
            | "focus"
            | "select"
            | "toggle"
            | "set_value"
            | "get_value"
            | "expand"
            | "collapse"
            | "scroll_into_view"
    ) {
        return Err(err_val(format!(
            "Unknown action '{action}'. Expected invoke, focus, select, toggle, set_value, get_value, expand, collapse, or scroll_into_view."
        )));
    }

    if !matches!(
        a.get("coord_space").and_then(Value::as_str),
        None | Some("screen" | "screenshot" | "normalized")
    ) {
        return Err(err_val("Unknown coordinate space"));
    }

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

    if a.get("x").is_some() || a.get("y").is_some() {
        let (px, py) = input::point(&a, "x", "y", active_frame.as_ref()).map_err(err_val)?;
        a["x"] = json!(px);
        a["y"] = json!(py);
    }

    let has_window_selector = a.get("window_id").is_some()
        || a.get("window_title").is_some()
        || a.get("process_name").is_some();
    let win = if has_window_selector {
        let selected = target::select_any(&a, ctx).map_err(err_val)?;
        if action != "focus" && !selected.is_visible_and_restored() {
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

    let use_broker = !target::current_process_elevated()
        && !target_hwnd.0.is_null()
        && target::is_window_elevated(target_hwnd);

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
        let hwnd_raw = target_hwnd.0 as usize as u64;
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

        let a_worker = a.clone();
        let task = tokio::task::spawn_blocking(move || {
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
                resolved_mark.as_ref(),
                mark_id_out,
                true,
                &cancel_worker,
                &check,
            )
        });

        tokio::time::timeout(Duration::from_secs(4), task)
            .await
            .map_err(|_| err_val("Provider timed out. Outcome unknown. Inspect before retrying."))?
            .map_err(|e| err_val(e.to_string()))??
    };

    if let Some(m) = mark_id_out {
        out["mark"] = json!(m);
    }
    if let Some(w) = win {
        out["window_id"] = json!(w.id);
        if let Some(text) = expect {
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
    execute_uia_action_impl(scoped_hwnd, args, mark, mark_id, false, &cancel, &check)
}

fn execute_uia_action_impl(
    scoped_hwnd: Option<HWND>,
    a_worker: &Value,
    resolved_mark: Option<&crate::control::MarkTarget>,
    mark_id_out: Option<u32>,
    emit_local_cues: bool,
    cancel_worker: &AtomicBool,
    check: &dyn Fn() -> Result<(), Value>,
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

            let mut pid = 0u32;
            let allow_disabled = action_worker == "get_value";
            let el = if let Some(mt) = resolved_mark {
                let target_h = scoped_hwnd.unwrap_or_else(|| HWND(mt.hwnd as *mut _));
                if !target_h.0.is_null() {
                    if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(target_h)).as_bool()
                        || !IsWindowVisible(target_h).as_bool()
                        || IsIconic(target_h).as_bool()
                    {
                        return Err(err_val(
                            "Window unavailable or minimized. Restore it with desktop_window(action='restore') and inspect again.",
                        ));
                    }
                    GetWindowThreadProcessId(target_h, Some(&mut pid));
                }
                find_element_for_mark(&ui, target_h, mt, allow_disabled, cancel_worker)
                    .map_err(err_val)?
            } else if let Some(h) = scoped_hwnd {
                if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(h)).as_bool()
                    || !IsWindowVisible(h).as_bool()
                    || IsIconic(h).as_bool()
                {
                    return Err(err_val(
                        "Window unavailable or minimized. Restore it with desktop_window(action='restore') and inspect again.",
                    ));
                }
                GetWindowThreadProcessId(h, Some(&mut pid));
                if id_filter.is_empty() && name_filter.is_empty() && type_filter.is_none() {
                    return Err(err_val(
                        "Specify name, automation_id, or control_type/role (or use desktop_window to focus/manage the window itself).",
                    ));
                }

                let root = ui
                    .ElementFromHandle(h)
                    .map_err(|e| err_val(target::diagnose_input_error(h, e.to_string())))?;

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

                if a_worker.get("x").is_some() || a_worker.get("y").is_some() {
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
            if action_worker != "get_value"
                && action_worker != "scroll_into_view"
                && el.CurrentIsOffscreen().is_ok_and(|b| b.as_bool())
                && let Ok(scroll_pat) = el
                    .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
            {
                if scroll_pat.ScrollIntoView().is_ok() {
                    scrolled_into_view = true;
                    std::thread::sleep(Duration::from_millis(35));
                }
            }

            let target_hwnd = scoped_hwnd.unwrap_or_else(|| GetForegroundWindow());

            let uia_err = |e: windows::core::Error| -> Value {
                let raw = format!("UI Automation: {e}. Check the result before retrying.");
                err_val(target::diagnose_input_error(target_hwnd, raw))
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
                        p.Invoke().map_err(uia_err)?;
                    } else if let Ok(legacy) = el
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        )
                    {
                        check()?;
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
                    p.Select().map_err(uia_err)?;
                    p.CurrentIsSelected().is_ok_and(|b| b.as_bool())
                }
                "toggle" => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .map_err(uia_err)?;
                    let before = p.CurrentToggleState().map_err(uia_err)?;
                    check()?;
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
                    p.Expand().map_err(uia_err)?;
                    let state = p.CurrentExpandCollapseState().ok();
                    if let Some(st) = state {
                        extra.insert("expand_state".into(), json!(expand_state_name(st)));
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
                    p.Collapse().map_err(uia_err)?;
                    let state = p.CurrentExpandCollapseState().ok();
                    if let Some(st) = state {
                        extra.insert("expand_state".into(), json!(expand_state_name(st)));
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
