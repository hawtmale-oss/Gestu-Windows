//! One checked dispatch path for physical mouse, keyboard and text events.
use super::*;
use crate::control::{self, Frame};
use std::time::Duration;
use windows::Win32::{
    Foundation::POINT,
    UI::{Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS, WindowsAndMessaging::GetCursorPos},
};

fn cursor() -> Result<(i32, i32), String> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.map_err(|e| e.to_string())?;
    Ok((p.x, p.y))
}
fn place(p: (i32, i32)) -> Result<(), String> {
    control::check()?;
    capture::display(p.0, p.1)?;
    unsafe { SetCursorPos(p.0, p.1) }.map_err(|e| e.to_string())?;
    if cursor()? != p {
        return Err("Windows constrained or moved the pointer. No click sent.".into());
    }
    Ok(())
}
fn mouse(flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                mouseData: data,
                ..Default::default()
            },
        },
    }
}
fn insert(events: &[INPUT]) -> Result<(), String> {
    let n = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) } as usize;
    if n != events.len() {
        return Err(format!(
            "Windows accepted {n}/{} events. Outcome unknown. Inspect before retrying.",
            events.len()
        ));
    }
    Ok(())
}
#[derive(Default)]
struct Held(Vec<INPUT>);
impl Held {
    fn down(&mut self, event: INPUT, release: INPUT) -> Result<(), String> {
        control::check()?;
        insert(&[event])?;
        self.0.push(release);
        Ok(())
    }
    fn release(&mut self) -> Result<(), String> {
        while let Some(up) = self.0.last() {
            insert(&[*up])?;
            self.0.pop();
        }
        Ok(())
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

pub(super) fn point(
    a: &Value,
    x: &str,
    y: &str,
    frame: Option<&Frame>,
) -> Result<(i32, i32), String> {
    let coord = |key: &str| {
        a[key]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| format!("Missing or invalid {key}"))
    };
    let (x, y) = (coord(x)?, coord(y)?);
    if a["coord_space"] == "screenshot" {
        let (x, y) = frame.ok_or("No frame")?.map(x as f64, y as f64)?;
        return Ok((x.floor() as i32, y.floor() as i32));
    }
    Ok((x, y))
}
fn guard(sig: &str) -> Result<(), String> {
    control::check()?;
    if unsafe { GetForegroundWindow() }.0.is_null() || capture::focus() != sig {
        return Err("Focus or display changed. Inspect before continuing.".into());
    }
    Ok(())
}
async fn hold(ms: u64, sig: &str) -> Result<(), String> {
    let mut left = ms;
    while left > 0 {
        let step = left.min(16);
        tokio::time::sleep(Duration::from_millis(step)).await;
        guard(sig)?;
        left -= step;
    }
    Ok(())
}

pub async fn run(id: &str, a: Value, ctx: &ToolContext) -> Result<Value, String> {
    run_bound(id, a, ctx, None).await
}

pub(super) async fn run_bound(
    id: &str,
    a: Value,
    ctx: &ToolContext,
    bound: Option<&target::Window>,
) -> Result<Value, String> {
    let sig = capture::focus();
    let original = capture::stamp();
    let observe = a["observe"] == true;
    if observe && !ctx.settings.is_tool_enabled("desktop_screenshot", true) {
        return Err("Desktop screenshots disabled".into());
    }
    if !matches!(
        a.get("coord_space").and_then(Value::as_str),
        None | Some("screen" | "screenshot")
    ) {
        return Err("Unknown coordinate space".into());
    }
    let frame = if a["coord_space"] == "screenshot" || control::explicit().is_some() {
        Some(Frame::latest("desktop", &original)?)
    } else {
        None
    };
    let window_frame = frame.as_ref().and_then(|f| f.window.as_ref());
    if let Some((w, _)) = window_frame
        && (bound.is_some_and(|win| win != w) || a["coord_space"] != "screenshot")
    {
        return Err("Use the matching window and screenshot coordinates".into());
    }
    let bound = bound.or_else(|| window_frame.map(|(w, _)| w));
    let here = cursor()?;
    let (mut start, end) = match id {
        "desktop_drag" => (
            Some(point(&a, "from_x", "from_y", frame.as_ref())?),
            Some(point(&a, "to_x", "to_y", frame.as_ref())?),
        ),
        "desktop_scroll" | "desktop_click" if a.get("x").is_none() && a.get("y").is_none() => {
            if id == "desktop_click" && a["current_position"] != true {
                return Err("Supply both x and y or explicitly request current_position".into());
            }
            (None, None)
        }
        "desktop_move_mouse" | "desktop_scroll" | "desktop_click" => {
            (Some(point(&a, "x", "y", frame.as_ref())?), None)
        }
        _ => (None, None),
    };
    for p in [start, end].into_iter().flatten() {
        capture::display(p.0, p.1)?;
    }
    if let Some(w) = bound {
        w.check()?;
        if start.is_none_or(|p| !w.contains(p)) || end.is_some_and(|p| !w.contains(p)) {
            return Err(
                "Window target covered. Use desktop_ui_action or reveal the window.".into(),
            );
        }
    }
    let button = match a["button"].as_str().unwrap_or("left") {
        "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => return Err("Unknown mouse button".into()),
    };
    let mods = if let Some(m) = a["modifiers"].as_str() {
        parse_combo(&format!("{m}+a")).ok_or("Unknown modifier")?.0
    } else {
        vec![]
    };
    let strokes = if id == "desktop_press_keys" {
        a["keys"]
            .as_str()
            .ok_or("Missing keys")?
            .split(',')
            .map(|s| parse_combo(s).ok_or_else(|| format!("Unknown key in {s}")))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![]
    };
    if strokes.len() > 32 {
        return Err("Too many chords".into());
    }
    let text = a["text"].as_str().unwrap_or_default();
    if id == "desktop_type_text" && (text.is_empty() || text.chars().count() > MAX_TYPED_CHARS) {
        return Err("Expected 1 to 4000 characters".into());
    }
    let delta = if id == "desktop_scroll" {
        a["amount"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .and_then(|n| n.checked_mul(120))
            .ok_or("Invalid scroll amount")?
    } else {
        0
    };
    let mut p = start.unwrap_or(here);
    let named = id == "desktop_click" && a["target"].is_string() && bound.is_some();
    let tracked = id == "desktop_click" && control::tracking() && !named;
    let lock = if tracked {
        if !mods.is_empty()
            || a["double"] == true
            || a["button"].as_str().is_some_and(|s| s != "left")
            || start.is_none()
        {
            return Err("Tracking needs one unmodified left click".into());
        }
        if !ctx.settings.is_tool_enabled("desktop_screenshot", true) {
            return Err("Screenshots disabled".into());
        }
        let reference = Frame::latest("desktop", &original)?;
        Some(reference.tracker(p.0 as f64, p.1 as f64)?)
    } else {
        None
    };
    let original_target = if named || tracked {
        Some(capture::ClickTarget::at(p).ok_or("Target unavailable")?)
    } else {
        None
    };
    // For bare screen clicks, revalidate the actual target through approval
    // and again after pointer movement. Keyboard and frame input stay focus-bound.
    let target = if id == "desktop_click"
        && start.is_some()
        && (frame.is_none() || window_frame.is_some())
        && mods.is_empty()
    {
        Some(capture::ClickTarget::at(p).ok_or("No visible click target")?)
    } else {
        None
    };
    let mut before = if observe || frame.is_some() || target.is_some() {
        capture::sample(p.0, p.1)
    } else {
        None
    };
    let detail = if id == "desktop_type_text" {
        format!(
            "{} characters into {}",
            text.chars().count(),
            read_active_window()["title"]
        )
    } else {
        if let Some(w) = bound {
            format!("{} in selected window {}", a, w.id)
        } else {
            format!("{} in {}", a, read_active_window()["title"])
        }
    };
    let label = if id == "desktop_click" && bound.is_some() {
        format!("{id} at ({}, {})", p.0, p.1)
    } else {
        id.to_owned()
    };
    if !confirm_desktop(ctx, &label, &detail).await {
        return Err("Desktop action declined".into());
    }
    let mut target = target;
    if let Some(original_target) = original_target {
        if let Some(w) = bound.filter(|_| named) {
            p = target::refresh_point(w, &a).await?;
        } else if let Some(lock) = lock {
            p = capture::locate(&lock)?;
        }
        if !original_target.same_root(p) || bound.is_some_and(|w| !w.contains(p)) {
            return Err("Reacquired target left its window".into());
        }
        start = Some(p);
        target = Some(capture::ClickTarget::at(p).ok_or("Target disappeared")?);
        before = if observe {
            capture::sample(p.0, p.1)
        } else {
            None
        };
    }
    let check_target = || match &target {
        Some(t) => t.guard(p, &sig),
        None => guard(&sig),
    };
    check_target()?;
    if let Some(f) = &frame {
        if let Some((win, b)) = window_frame {
            if win.bounds()? != *b {
                return Err("Window geometry changed during approval".into());
            }
            f.validate("desktop", &win.id)?;
        } else {
            f.validate("desktop", &capture::stamp())?;
        }
    }
    let now = cursor()?;
    let jitter = if id == "desktop_click" && start.is_some() {
        4
    } else {
        0
    };
    if now.0.abs_diff(here.0).max(now.1.abs_diff(here.1)) > jitter {
        return Err("Pointer moved during approval. Observe again.".into());
    }
    if !named
        && !tracked
        && before.as_ref().is_some_and(|pixels| {
            capture::sample(p.0, p.1).is_none_or(|new| crate::tracking::changed(pixels, &new, 4))
        })
    {
        return Err("Target appearance changed during approval. Observe again.".into());
    }
    control::claim(
        "desktop",
        frame.as_ref(),
        &format!("{id}:{start:?}:{end:?}:{button:?}:{delta}:{}", a["keys"]),
    )?;
    control::reset_pixels();
    capture::invalidate();
    let input_activity = crate::activity::input();
    if let Some(p) = start {
        place(p)?;
    }
    let mut held = Held::default();
    for m in mods {
        held.down(vk_input(m, false), vk_input(m, true))?;
    }
    check_target()?;
    match id {
        "desktop_click" | "desktop_drag" => {
            if cursor()? != p {
                return Err("Pointer moved".into());
            }
            if let Some(dest) = end {
                held.down(mouse(button.0, 0), mouse(button.1, 0))?;
                let steps = (((p.0 - dest.0).abs() + (p.1 - dest.1).abs()) / 45).clamp(3, 18);
                let mut last = p;
                for i in 1..=steps {
                    hold(6, &sig).await?;
                    if cursor()? != last {
                        return Err("Pointer taken over. Drag interrupted.".into());
                    }
                    last = (
                        p.0 + (dest.0 - p.0) * i / steps,
                        p.1 + (dest.1 - p.1) * i / steps,
                    );
                    place(last)?;
                }
            } else {
                let pair = [mouse(button.0, 0), mouse(button.1, 0)];
                let events = if a["double"] == true {
                    pair.repeat(2)
                } else {
                    pair.to_vec()
                };
                if let Err(e) = insert(&events) {
                    let _ = insert(&[pair[1]]);
                    return Err(e);
                }
            }
        }
        "desktop_scroll" => insert(&[mouse(MOUSEEVENTF_WHEEL, delta as u32)])?,
        "desktop_type_text" => {
            for chunk in text.encode_utf16().collect::<Vec<_>>().chunks(64) {
                guard(&sig)?;
                let inputs = chunk
                    .iter()
                    .flat_map(|&unit| {
                        [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP].map(|flags| {
                            INPUT {
                                r#type: INPUT_KEYBOARD,
                                Anonymous: INPUT_0 {
                                    ki: KEYBDINPUT {
                                        wScan: unit,
                                        dwFlags: flags,
                                        ..Default::default()
                                    },
                                },
                            }
                        })
                    })
                    .collect::<Vec<_>>();
                insert(&inputs)?;
            }
        }
        "desktop_press_keys" => {
            for (i, (mods, key)) in strokes.into_iter().enumerate() {
                if i != 0 {
                    hold(16, &sig).await?
                }
                for m in mods {
                    held.down(vk_input(m, false), vk_input(m, true))?;
                }
                held.down(vk_input(key, false), vk_input(key, true))?;
                hold(a["hold_ms"].as_u64().unwrap_or(0).min(2000), &sig).await?;
                held.release()?;
            }
        }
        "desktop_move_mouse" => {}
        _ => return Err("Unsupported input".into()),
    }
    held.release()?;
    drop(input_activity);
    let mut verification = if id == "desktop_move_mouse" {
        "position_verified"
    } else {
        "unknown"
    };
    let expected = a["expect_title"].as_str().filter(|s| !s.is_empty());
    if let Some(title) = expected {
        let deadline = tokio::time::Instant::now()
            + Duration::from_millis(a["timeout_ms"].as_u64().unwrap_or(1500).min(10000));
        loop {
            control::check()?;
            if read_active_window()["title"]
                .as_str()
                .is_some_and(|s| s.contains(title))
            {
                verification = "expected_title_found";
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                verification = "condition_unconfirmed";
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    } else if observe {
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(16)).await;
            control::check()?;
            if capture::focus() != sig {
                verification = "foreground_changed";
                break;
            }
            if before.as_ref().is_some_and(|pixels| {
                capture::sample(p.0, p.1)
                    .is_some_and(|new| crate::tracking::changed(pixels, &new, 4))
            }) {
                verification = "region_changed";
                break;
            }
        }
    }
    let mut out = json!({"success":true,"delivery":"inserted","verification":verification,"active_window":read_active_window()});
    if tracked {
        out["tracked"] = json!(true);
    }
    if start.is_some() {
        let (x, y) = end.unwrap_or(p);
        out["x"] = json!(x);
        out["y"] = json!(y);
    }
    if observe {
        let mut view = json!({"fresh":true});
        if let Some(w) = bound {
            view["window_id"] = json!(w.id);
        }
        match capture::shot(&view, ctx).await {
            Ok(view) => out
                .as_object_mut()
                .unwrap()
                .extend(view.as_object().unwrap().clone()),
            Err(e) => out["observation_error"] = json!(e),
        }
    }
    if verification == "condition_unconfirmed" {
        out["success"] = json!(false);
        out["error"] =
            json!("Input inserted. Expected title unconfirmed. Inspect before repeating.");
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pairs_and_f() {
        assert!(point(&json!({"x":0}), "x", "y", None).is_err());
        for k in ["ctrl+f", "ctrl+shift+F", "f1", "F12", "ctrl+s"] {
            assert!(parse_combo(k).is_some())
        }
        assert!(parse_combo("F13").is_none());
    }
}
