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
                    "x": {"type": "integer"},
                    "y": {"type": "integer"},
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
    if !ctx.settings.is_tool_enabled("desktop_ui_tree", true) {
        return Err(err_val("UI inspection disabled"));
    }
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
    let pick_index = a["index"].as_u64().map(|n| n as usize);

    let scoped = win.clone();
    let sig = capture::stamp();

    if action != "get_value" {
        if !confirm_desktop(
            ctx,
            &action,
            &format!(
                "{} {} ({}) in {}",
                name_filter,
                id_filter,
                type_filter.as_deref().unwrap_or("*"),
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
        crate::control::claim("desktop", None, &action).map_err(err_val)?;
    }

    let _activity = if action != "get_value" {
        Some(crate::activity::input())
    } else {
        None
    };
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

    let action_worker = action.clone();
    let a_worker = a.clone();
    let task = tokio::task::spawn_blocking(move || unsafe {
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
                && let Some(w) = &scoped
            {
                target::activate_window(w.handle()).map_err(err_val)?;
                if id_filter.is_empty() && name_filter.is_empty() && type_filter.is_none() {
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
            let el = if let Some(w) = &scoped {
                w.check().map_err(err_val)?;
                pid = w.pid;
                if id_filter.is_empty() && name_filter.is_empty() && type_filter.is_none() {
                    return Err(err_val(
                        "Specify name, automation_id, or control_type/role (or use desktop_window to focus/manage the window itself).",
                    ));
                }

                let root = ui.ElementFromHandle(w.handle()).map_err(|e| {
                    err_val(target::diagnose_input_error(w.handle(), e.to_string()))
                })?;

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
                        &cancel_worker,
                    )
                    .map_err(err_val)?;
                }

                if matches.is_empty() {
                    if !target::current_process_elevated() && target::is_window_elevated(w.handle())
                    {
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

            let target_hwnd = scoped
                .as_ref()
                .map(|w| w.handle())
                .unwrap_or_else(|| GetForegroundWindow());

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

            let uia_err = |e: windows::core::Error| -> Value {
                let raw = format!("UI Automation: {e}. Check the result before retrying.");
                err_val(target::diagnose_input_error(target_hwnd, raw))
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
                    let message = scoped.as_ref().and_then(|win| {
                        use windows::Win32::UI::WindowsAndMessaging::*;
                        if GetForegroundWindow() == win.handle()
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
                            || GetAncestor(h, GA_ROOT) != win.handle()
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
                        let w = scoped.as_ref().ok_or_else(|| {
                            err_val("Invoke unavailable. Try action='select'/'toggle'/'expand' or desktop_click.")
                        })?;
                        let h = el.CurrentNativeWindowHandle().map_err(uia_err)?;
                        let mut class = [0u16; 64];
                        let n = GetClassNameW(h, &mut class).max(0) as usize;
                        if el.CurrentControlType().ok() != Some(UIA_ButtonControlTypeId)
                            || GetAncestor(h, GA_ROOT) != w.handle()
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
            if let Some(obj) = out.as_object_mut() {
                obj.extend(extra);
            }
            Ok(out)
        })();
        if init {
            CoUninitialize();
        }
        result
    });

    let mut out = tokio::time::timeout(Duration::from_secs(4), task)
        .await
        .map_err(|_| err_val("Provider timed out. Outcome unknown. Inspect before retrying."))?
        .map_err(|e| err_val(e.to_string()))??;

    if let Some(w) = win {
        out["window_id"] = json!(w.id);
        if let Some(text) = expect {
            target::verify(&mut out, &w, &text, 1200).await;
        }
    }
    Ok(out)
}
