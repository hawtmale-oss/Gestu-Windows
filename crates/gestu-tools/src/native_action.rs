//! Reacquire the UI Automation element at its observed center after approval.
use super::*;
use std::{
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
        ToolSchema{name:self.id().into(),description:"Resolve one exact name or automation_id in window_id or window_title, even in background. No pointer movement. Omit window for legacy foreground x,y. Focus requires foreground.".into(),
            parameters:json!({"type":"object","properties":{
                "window_id":{"type":"string"},"window_title":{"type":"string"},"expect_text":{"type":"string"},
                "x":{"type":"integer"},"y":{"type":"integer"},"name":{"type":"string"},"automation_id":{"type":"string"},
                "action":{"type":"string","enum":["focus","invoke","select","set_value","toggle"]},
                "value":{"type":"string"},"intent_id":{"type":"string"}
            },"required":["action"]})}
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            run(args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}
async fn run(a: Value, ctx: &ToolContext) -> Result<Value, String> {
    if !ctx.settings.is_tool_enabled("desktop_ui_tree", true) {
        return Err("UI inspection disabled".into());
    }
    let win = if a.get("window_id").is_some() || a.get("window_title").is_some() {
        Some(target::select(&a, ctx)?)
    } else {
        None
    };
    let expect = if a.get("expect_text").is_some() {
        if win.is_none() {
            return Err("Expected text needs an explicit window".into());
        }
        Some(
            a["expect_text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Missing expected text")?
                .to_owned(),
        )
    } else {
        None
    };
    let scoped = win.clone();
    let sig = capture::stamp();
    let action = a["action"].as_str().ok_or("Missing action")?;
    if !confirm_desktop(
        ctx,
        action,
        &format!(
            "{} {} in {}",
            a["name"],
            a["automation_id"],
            if let Some(w) = &win {
                json!({"window_id":w.id,"window_title":a["window_title"]})
            } else {
                read_active_window()["title"].clone()
            }
        ),
    )
    .await
    {
        return Err("Declined".into());
    }
    crate::control::claim("desktop", None, action)?;
    let _activity = crate::activity::input();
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
    let task = tokio::task::spawn_blocking(move || unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let result = (|| -> Result<Value, String> {
            let coord = |key: &str| {
                a[key]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or("Invalid control center")
            };
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.to_string())?;
            let id = a["automation_id"].as_str().unwrap_or("");
            let name = a["name"].as_str().unwrap_or("");
            let mut pid = 0;
            let el = if let Some(w) = &scoped {
                w.check()?;
                pid = w.pid;
                let (prop, query) = if !id.is_empty() {
                    (UIA_AutomationIdPropertyId, id)
                } else if !name.is_empty() {
                    (UIA_NamePropertyId, name)
                } else {
                    return Err("Specify an exact name or automation_id".into());
                };
                let condition = ui
                    .CreatePropertyCondition(prop, &query.into())
                    .map_err(|e| e.to_string())?;
                let root = ui
                    .ElementFromHandle(w.handle())
                    .map_err(|e| e.to_string())?;
                let list = root
                    .FindAll(TreeScope_Descendants, &condition)
                    .map_err(|e| e.to_string())?;
                if list.Length().map_err(|e| e.to_string())? != 1 {
                    return Err("Expected one exact control in the selected window".into());
                }
                let element = list.GetElement(0).map_err(|e| e.to_string())?;
                if a.get("x").is_some() || a.get("y").is_some() {
                    let rect = element
                        .CurrentBoundingRectangle()
                        .map_err(|e| e.to_string())?;
                    if !(rect.left..rect.right).contains(&coord("x")?)
                        || !(rect.top..rect.bottom).contains(&coord("y")?)
                    {
                        return Err("Control position changed".into());
                    }
                }
                element
            } else {
                GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
                ui.ElementFromPoint(POINT {
                    x: coord("x")?,
                    y: coord("y")?,
                })
                .map_err(|e| e.to_string())?
            };
            if pid == 0
                || el.CurrentProcessId().ok() != Some(pid as i32)
                || (id.is_empty() && name.is_empty())
                || (!id.is_empty()
                    && el
                        .CurrentAutomationId()
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                        != id)
                || (!name.is_empty()
                    && el.CurrentName().map(|s| s.to_string()).unwrap_or_default() != name)
                || !el.CurrentIsEnabled().is_ok_and(|b| b.as_bool())
                || el.CurrentIsPassword().map_or(true, |b| b.as_bool())
                || el.CurrentIsOffscreen().map_or(true, |b| b.as_bool())
            {
                return Err("Target changed, disabled, protected or off screen. Inspect the foreground again.".into());
            }
            let check = || -> Result<(), String> {
                if expired.load(Ordering::Acquire)
                    || lease.as_ref().is_some_and(|l| !l.valid())
                    || generation != gestu_llm::control::generation()
                    || scoped.is_none() && capture::stamp() != sig
                    || scoped.as_ref().is_some_and(|w| {
                        w.check().is_err()
                            || a["action"] == "focus" && GetForegroundWindow() != w.handle()
                    })
                {
                    return Err("Native control interrupted".into());
                }
                Ok(())
            };
            let err = |e: windows::core::Error| {
                format!("UI Automation: {e}. Check the result before retrying.")
            };
            let mut delivery = "uia";
            let verified = match a["action"].as_str() {
                Some("focus") => {
                    check()?;
                    el.SetFocus().map_err(err)?;
                    el.CurrentHasKeyboardFocus().is_ok_and(|b| b.as_bool())
                }
                Some("invoke") => {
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
                            return Err(
                                "Button notification outcome unknown. Inspect before repeating."
                                    .into(),
                            );
                        }
                        delivery = "button_notification";
                    } else if let Ok(p) =
                        el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    {
                        check()?;
                        p.Invoke().map_err(err)?;
                    } else {
                        use windows::Win32::{Foundation::WPARAM, UI::WindowsAndMessaging::*};
                        let w = scoped
                            .as_ref()
                            .ok_or("Invoke unavailable. Use a visible screen click.")?;
                        let h = el.CurrentNativeWindowHandle().map_err(err)?;
                        let mut class = [0u16; 64];
                        let n = GetClassNameW(h, &mut class).max(0) as usize;
                        if el.CurrentControlType().ok() != Some(UIA_ButtonControlTypeId)
                            || GetAncestor(h, GA_ROOT) != w.handle()
                            || !String::from_utf16_lossy(&class[..n]).eq_ignore_ascii_case("Button")
                        {
                            return Err("Background invoke unsupported. Reveal the control and use desktop_click.".into());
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
                            return Err(
                                "Button message outcome unknown. Inspect before repeating.".into(),
                            );
                        }
                        delivery = "button_message";
                    }
                    false
                }
                Some("select") => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                            UIA_SelectionItemPatternId,
                        )
                        .map_err(err)?;
                    check()?;
                    p.Select().map_err(err)?;
                    p.CurrentIsSelected().is_ok_and(|b| b.as_bool())
                }
                Some("toggle") => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .map_err(err)?;
                    let before = p.CurrentToggleState().map_err(err)?;
                    check()?;
                    p.Toggle().map_err(err)?;
                    p.CurrentToggleState().is_ok_and(|s| s != before)
                }
                Some("set_value") => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .map_err(err)?;
                    let v = a["value"]
                        .as_str()
                        .filter(|s| s.chars().count() <= MAX_TYPED_CHARS)
                        .ok_or("Invalid value")?;
                    check()?;
                    p.SetValue(&v.into()).map_err(err)?;
                    p.CurrentValue().is_ok_and(|s| s.to_string() == v)
                }
                _ => return Err("Unknown action".into()),
            };
            Ok(
                json!({"success":true,"delivery":delivery,"verification":if verified{"verified"}else{"unknown"},"active_window":read_active_window()}),
            )
        })();
        if init {
            CoUninitialize();
        }
        result
    });
    let mut out = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .map_err(|_| "Provider timed out. Outcome unknown. Inspect before retrying.")?
        .map_err(|e| e.to_string())??;
    if let Some(w) = win {
        out["window_id"] = json!(w.id);
        if let Some(text) = expect {
            target::verify(&mut out, &w, &text, 1200).await;
        }
    }
    Ok(out)
}
