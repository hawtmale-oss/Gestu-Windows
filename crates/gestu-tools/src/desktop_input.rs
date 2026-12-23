//! One checked dispatch path for physical mouse, keyboard and text events.
use super::*;
use crate::activity::CursorMode;
use crate::control::{self, Frame, MarkTarget};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::POINT,
    UI::{
        Input::KeyboardAndMouse::{
            MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
        },
        WindowsAndMessaging::{
            GetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        },
    },
};

/// Maximum click-and-hold duration in milliseconds (`0..=5000`).
pub const MAX_CLICK_HOLD_MS: u64 = 5000;

/// Clamps mouse click-and-hold duration to `0..=5000` milliseconds.
pub const fn clamp_click_hold_ms(hold_ms: u64) -> u64 {
    if hold_ms > MAX_CLICK_HOLD_MS {
        MAX_CLICK_HOLD_MS
    } else {
        hold_ms
    }
}

#[derive(Clone)]
pub(crate) struct InputOptions {
    pub require_confirm: bool,
    pub claim_action: bool,
    pub fast_glide: bool,
    pub mark_hint: Option<MarkTarget>,
    pub frame_override: Option<Frame>,
}

impl InputOptions {
    pub(crate) fn standalone() -> Self {
        Self {
            require_confirm: true,
            claim_action: true,
            fast_glide: false,
            mark_hint: None,
            frame_override: None,
        }
    }

    pub(crate) fn macro_step(
        mark_hint: Option<MarkTarget>,
        frame_override: Option<Frame>,
    ) -> Self {
        Self {
            require_confirm: false,
            claim_action: false,
            fast_glide: true,
            mark_hint,
            frame_override,
        }
    }
}

/// Converts physical virtual-desktop pixel `(x, y)` into `0..=65535` normalized coordinates
/// for `SendInput(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)`.
pub(super) fn virtual_desktop_abs_coords(
    x: i32,
    y: i32,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
) -> Option<(i32, i32)> {
    if vw <= 0 || vh <= 0 {
        return None;
    }
    let map_axis = |v: i32, origin: i32, span: i32| -> i32 {
        if v <= origin {
            0
        } else if v >= origin + span - 1 {
            65535
        } else {
            (((i64::from(v - origin) * 65536) + 32768) / i64::from(span)).clamp(0, 65535) as i32
        }
    };
    Some((map_axis(x, vx, vw), map_axis(y, vy, vh)))
}

struct DragTrailGuard {
    from: [i32; 2],
    last: [i32; 2],
    active: bool,
}
impl DragTrailGuard {
    fn start(from: [i32; 2]) -> Self {
        crate::activity::emit_drag_trail(from, from, true);
        Self {
            from,
            last: from,
            active: true,
        }
    }
    fn update(&mut self, to: [i32; 2]) {
        self.last = to;
        crate::activity::emit_drag_trail(self.from, to, true);
    }
    fn finish(mut self) {
        self.active = false;
        crate::activity::emit_drag_trail(self.from, self.last, false);
    }
}
impl Drop for DragTrailGuard {
    fn drop(&mut self) {
        if self.active {
            crate::activity::emit_drag_trail(self.from, self.last, false);
        }
    }
}

fn cursor() -> Result<(i32, i32), String> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.map_err(|e| e.to_string())?;
    Ok((p.x, p.y))
}

fn target_hwnd_at(p: (i32, i32)) -> HWND {
    target::top_window_at_ignoring_own_overlays(p)
}

/// Moves the physical pointer to `p` using `SendInput(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE |
/// MOUSEEVENTF_VIRTUALDESK)` so `WH_MOUSE_LL` sees `LLMHF_INJECTED` and does not trip user
/// takeover hooks. Verifies with `GetCursorPos` and falls back to `SetCursorPos` only if needed.
/// Physical cursor ALWAYS stays where it finishes (never restored/teleported back after input).
fn place(p: (i32, i32), target_hwnd_raw: usize) -> Result<(), String> {
    let target_hwnd = HWND(target_hwnd_raw as *mut _);
    control::check()?;
    capture::display(p.0, p.1)?;

    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };

    let mut sent_via_sendinput = false;
    if let Some((abs_x, abs_y)) = virtual_desktop_abs_coords(p.0, p.1, vx, vy, vw, vh) {
        let ev = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ..Default::default()
                },
            },
        };
        crate::input_watch::record_agent_input_now();
        let n = unsafe { SendInput(&[ev], std::mem::size_of::<INPUT>() as i32) };
        crate::input_watch::record_agent_input_now();
        if n == 1 {
            sent_via_sendinput = true;
        }
    }

    let mut landed = cursor()?;
    if landed != p && sent_via_sendinput {
        // Brief 1ms re-read in case Win32 input queue hasn't flushed cursor pos yet.
        std::thread::sleep(Duration::from_millis(1));
        landed = cursor()?;
    }

    if landed != p {
        // Fallback to SetCursorPos for mixed-DPI / sub-pixel virtual desktop rounding.
        unsafe { SetCursorPos(p.0, p.1) }
            .map_err(|e| target::diagnose_input_error(target_hwnd, e.to_string()))?;
        landed = cursor()?;
    }

    if landed != p {
        let under = target_hwnd_at(p);
        if !target::current_process_elevated()
            && (target::is_window_elevated(target_hwnd) || target::is_window_elevated(under))
        {
            return Err(target::uipi_blocked_error());
        }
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

fn insert(events: &[INPUT], target_hwnd_raw: usize) -> Result<(), String> {
    let target_hwnd = HWND(target_hwnd_raw as *mut _);
    crate::input_watch::record_agent_input_now();
    let n = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) } as usize;
    crate::input_watch::record_agent_input_now();
    if n != events.len() {
        let base = format!(
            "Windows accepted {n}/{} events. Outcome unknown. Inspect before retrying.",
            events.len()
        );
        return Err(target::diagnose_input_error(target_hwnd, base));
    }
    Ok(())
}

struct Held {
    events: Vec<INPUT>,
    target_hwnd_raw: usize,
}
impl Held {
    fn new(target_hwnd_raw: usize) -> Self {
        Self {
            events: Vec::new(),
            target_hwnd_raw,
        }
    }
    fn down(&mut self, event: INPUT, release: INPUT) -> Result<(), String> {
        control::check()?;
        insert(&[event], self.target_hwnd_raw)?;
        self.events.push(release);
        Ok(())
    }
    fn release(&mut self) -> Result<(), String> {
        while let Some(up) = self.events.last() {
            insert(&[*up], self.target_hwnd_raw)?;
            self.events.pop();
        }
        Ok(())
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

pub(crate) fn point(
    a: &Value,
    x: &str,
    y: &str,
    frame: Option<&Frame>,
) -> Result<(i32, i32), String> {
    if a["coord_space"] == "normalized" {
        let coord_f = |key: &str| {
            a[key]
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("Missing or invalid {key}"))
        };
        let (nx, ny) = (coord_f(x)?, coord_f(y)?);
        return frame
            .ok_or("No frame for normalized coordinates. Capture or observe first.")?
            .map_normalized(nx, ny);
    }
    if a["coord_space"] == "screenshot" {
        let coord_f = |key: &str| {
            a[key]
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("Missing or invalid {key}"))
        };
        let (sx, sy) = (coord_f(x)?, coord_f(y)?);
        let (px, py) = frame.ok_or("No frame")?.map(sx, sy)?;
        return Ok((px.floor() as i32, py.floor() as i32));
    }
    let coord = |key: &str| {
        a[key]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| format!("Missing or invalid {key}"))
    };
    Ok((coord(x)?, coord(y)?))
}

fn guard(sig: &str) -> Result<(), String> {
    control::check()?;
    if unsafe { GetForegroundWindow() }.0.is_null() || capture::focus() != sig {
        return Err("Focus or display changed. Inspect before continuing.".into());
    }
    Ok(())
}

async fn hold(ms: u64, sig: &str, check_focus: bool) -> Result<(), String> {
    let mut left = ms;
    while left > 0 {
        let step = left.min(16);
        tokio::time::sleep(Duration::from_millis(step)).await;
        if check_focus {
            guard(sig)?;
        } else {
            control::check()?;
        }
        left -= step;
    }
    Ok(())
}

pub(super) fn is_keyboard_tool(id: &str) -> bool {
    matches!(id, "desktop_type_text" | "desktop_press_keys")
}

pub(super) fn is_instant_approval(
    elapsed: Duration,
    fg_was_self: bool,
    fg_is_self_now: bool,
) -> bool {
    let fg_shifted_to_self = !fg_was_self && fg_is_self_now;
    elapsed < Duration::from_millis(50) && !fg_shifted_to_self
}

pub(super) fn should_check_pointer_stationary(
    did_reveal: bool,
    restored_after_approval: bool,
    instant_approval: bool,
) -> bool {
    !did_reveal && !restored_after_approval && instant_approval
}

pub(super) fn should_check_before_pixels(
    named: bool,
    tracked: bool,
    did_reveal: bool,
    restored_after_approval: bool,
    instant_approval: bool,
) -> bool {
    !named && !tracked && !did_reveal && !restored_after_approval && instant_approval
}

pub(crate) fn resolve_scroll_event(
    amount: i64,
    direction: Option<&str>,
) -> Result<(MOUSE_EVENT_FLAGS, i32), String> {
    let amt = i32::try_from(amount).map_err(|_| "Invalid scroll amount".to_string())?;
    let Some(dir) = direction.map(str::trim).filter(|s| !s.is_empty()) else {
        let delta = amt.checked_mul(120).ok_or("Invalid scroll amount")?;
        return Ok((MOUSEEVENTF_WHEEL, delta));
    };
    let mag = amt.checked_abs().ok_or("Invalid scroll amount")?;
    match dir.to_ascii_lowercase().as_str() {
        "up" => Ok((
            MOUSEEVENTF_WHEEL,
            mag.checked_mul(120).ok_or("Invalid scroll amount")?,
        )),
        "down" => Ok((
            MOUSEEVENTF_WHEEL,
            mag.checked_mul(-120).ok_or("Invalid scroll amount")?,
        )),
        "right" => Ok((
            MOUSEEVENTF_HWHEEL,
            mag.checked_mul(120).ok_or("Invalid scroll amount")?,
        )),
        "left" => Ok((
            MOUSEEVENTF_HWHEEL,
            mag.checked_mul(-120).ok_or("Invalid scroll amount")?,
        )),
        other => Err(format!(
            "Unknown scroll direction '{other}'. Expected up, down, left, or right."
        )),
    }
}

pub(super) fn build_type_text_inputs(text: &str) -> Vec<INPUT> {
    let mut out = Vec::with_capacity(text.len() * 2);
    let mut chars = text.chars().peekable();
    let mut utf16_buf = [0u16; 2];
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(vk_input(VK_RETURN, false));
                out.push(vk_input(VK_RETURN, true));
            }
            '\n' => {
                out.push(vk_input(VK_RETURN, false));
                out.push(vk_input(VK_RETURN, true));
            }
            '\t' => {
                out.push(vk_input(VK_TAB, false));
                out.push(vk_input(VK_TAB, true));
            }
            other => {
                for unit in other.encode_utf16(&mut utf16_buf).iter().copied() {
                    for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
                        out.push(INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wScan: unit,
                                    dwFlags: flags,
                                    ..Default::default()
                                },
                            },
                        });
                    }
                }
            }
        }
    }
    out
}

struct BrokerHeld {
    events: Vec<INPUT>,
}

impl BrokerHeld {
    fn new() -> Self {
        Self { events: Vec::new() }
    }

    fn send_raw(events: &[INPUT]) -> Result<(), String> {
        crate::input_watch::record_agent_input_now();
        let n = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) } as usize;
        crate::input_watch::record_agent_input_now();
        if n != events.len() {
            return Err(format!(
                "Windows accepted {n}/{} elevated broker input events.",
                events.len()
            ));
        }
        Ok(())
    }

    fn down(&mut self, event: INPUT, release: INPUT) -> Result<(), String> {
        Self::send_raw(&[event])?;
        self.events.push(release);
        Ok(())
    }

    fn release(&mut self) -> Result<(), String> {
        while let Some(up) = self.events.last() {
            Self::send_raw(&[*up])?;
            self.events.pop();
        }
        Ok(())
    }
}

impl Drop for BrokerHeld {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn place_direct_broker(p: (i32, i32)) -> Result<(), String> {
    capture::display(p.0, p.1)?;
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };

    let mut sent_via_sendinput = false;
    if let Some((abs_x, abs_y)) = virtual_desktop_abs_coords(p.0, p.1, vx, vy, vw, vh) {
        let ev = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ..Default::default()
                },
            },
        };
        crate::input_watch::record_agent_input_now();
        let n = unsafe { SendInput(&[ev], std::mem::size_of::<INPUT>() as i32) };
        crate::input_watch::record_agent_input_now();
        if n == 1 {
            sent_via_sendinput = true;
        }
    }

    let mut landed = cursor()?;
    if landed != p && sent_via_sendinput {
        std::thread::sleep(Duration::from_millis(1));
        landed = cursor()?;
    }

    if landed != p {
        unsafe { SetCursorPos(p.0, p.1) }.map_err(|e| e.to_string())?;
        landed = cursor()?;
    }

    if landed != p {
        return Err("Windows constrained or moved the pointer during elevated move.".into());
    }
    Ok(())
}

pub(crate) fn broker_move(x: i32, y: i32) -> Result<(), String> {
    place_direct_broker((x, y))
}

#[allow(dead_code)]
pub(crate) fn broker_click(
    x: Option<i32>,
    y: Option<i32>,
    button: &str,
    double: bool,
    modifiers: Option<&str>,
) -> Result<(), String> {
    broker_click_with_hold(x, y, button, double, modifiers, 0)
}

pub(crate) fn broker_click_with_hold(
    x: Option<i32>,
    y: Option<i32>,
    button: &str,
    double: bool,
    modifiers: Option<&str>,
    hold_ms: u64,
) -> Result<(), String> {
    let btn = match button {
        "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => return Err("Unknown mouse button".into()),
    };
    let mods = if let Some(m) = modifiers.map(str::trim).filter(|s| !s.is_empty()) {
        parse_combo(&format!("{m}+a")).ok_or("Unknown modifier")?.0
    } else {
        vec![]
    };
    let hold_ms = clamp_click_hold_ms(hold_ms);
    if let (Some(px), Some(py)) = (x, y) {
        place_direct_broker((px, py))?;
    }
    let mut held = BrokerHeld::new();
    for m in mods {
        held.down(vk_input(m, false), vk_input(m, true))?;
    }
    let pair = [mouse(btn.0, 0), mouse(btn.1, 0)];
    if hold_ms == 0 {
        let events = if double { pair.repeat(2) } else { pair.to_vec() };
        if let Err(e) = BrokerHeld::send_raw(&events) {
            let _ = BrokerHeld::send_raw(&[pair[1]]);
            return Err(e);
        }
    } else {
        let clicks = if double { 2 } else { 1 };
        for i in 0..clicks {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(16));
            }
            let mut btn_held = BrokerHeld::new();
            btn_held.down(pair[0], pair[1])?;
            std::thread::sleep(Duration::from_millis(hold_ms));
            btn_held.release()?;
        }
    }
    held.release()
}

/// Synchronous physical mouse click with optional click-and-hold (`hold_ms` clamped to `0..=5000`).
/// Respects the quiet-interval input gap when not inside the elevated broker process and leaves
/// the physical pointer where it finishes (never saving/restoring cursor position).
#[allow(dead_code)]
pub fn click_at_with_hold(
    x: Option<i32>,
    y: Option<i32>,
    button: &str,
    clicks: u32,
    modifiers: Option<&str>,
    hold_ms: u64,
    target_hwnd_raw: usize,
) -> Result<(), String> {
    let btn = match button {
        "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => return Err("Unknown mouse button".into()),
    };
    let mods = if let Some(m) = modifiers.map(str::trim).filter(|s| !s.is_empty()) {
        parse_combo(&format!("{m}+a")).ok_or("Unknown modifier")?.0
    } else {
        vec![]
    };
    let clicks = clicks.clamp(1, 3);
    let hold_ms = clamp_click_hold_ms(hold_ms);

    if !crate::input_watch::is_broker_process() {
        if let Err(busy) =
            crate::input_watch::wait_for_input_gap(crate::input_watch::InputGapKind::SystemInput)
        {
            control::check()?;
            return Err(busy.to_string());
        }
    }

    if let (Some(px), Some(py)) = (x, y) {
        place((px, py), target_hwnd_raw)?;
    }

    let mut held = Held::new(target_hwnd_raw);
    for m in mods {
        held.down(vk_input(m, false), vk_input(m, true))?;
    }

    let pair = [mouse(btn.0, 0), mouse(btn.1, 0)];
    if hold_ms == 0 {
        let events = pair.repeat(clicks as usize);
        if let Err(e) = insert(&events, target_hwnd_raw) {
            let _ = insert(&[pair[1]], target_hwnd_raw);
            return Err(e);
        }
    } else {
        for i in 0..clicks {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(16));
                control::check()?;
            }
            let mut btn_held = Held::new(target_hwnd_raw);
            btn_held.down(pair[0], pair[1])?;
            let mut remaining = hold_ms;
            while remaining > 0 {
                let slice = remaining.min(16);
                std::thread::sleep(Duration::from_millis(slice));
                control::check()?;
                remaining -= slice;
            }
            btn_held.release()?;
        }
    }

    held.release()?;
    if target_hwnd_raw != 0 {
        crate::input_watch::record_agent_window_action(target_hwnd_raw as u64);
        crate::input_watch::watch_window(
            target_hwnd_raw as u64,
            target::window_title(HWND(target_hwnd_raw as *mut _)),
        );
    }
    Ok(())
}

pub(crate) fn broker_drag(
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    button: &str,
    modifiers: Option<&str>,
) -> Result<(), String> {
    let btn = match button {
        "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => return Err("Unknown mouse button".into()),
    };
    let mods = if let Some(m) = modifiers.map(str::trim).filter(|s| !s.is_empty()) {
        parse_combo(&format!("{m}+a")).ok_or("Unknown modifier")?.0
    } else {
        vec![]
    };
    place_direct_broker((from_x, from_y))?;
    let mut held = BrokerHeld::new();
    for m in mods {
        held.down(vk_input(m, false), vk_input(m, true))?;
    }
    held.down(mouse(btn.0, 0), mouse(btn.1, 0))?;
    let steps = (((from_x - to_x).abs() + (from_y - to_y).abs()) / 45).clamp(3, 18);
    for i in 1..=steps {
        std::thread::sleep(Duration::from_millis(6));
        let next = (
            from_x + (to_x - from_x) * i / steps,
            from_y + (to_y - from_y) * i / steps,
        );
        place_direct_broker(next)?;
    }
    held.release()
}

pub(crate) fn broker_scroll(
    x: Option<i32>,
    y: Option<i32>,
    direction: Option<&str>,
    ticks: i32,
) -> Result<(), String> {
    let (flag, delta) = resolve_scroll_event(i64::from(ticks), direction)?;
    if let (Some(px), Some(py)) = (x, y) {
        place_direct_broker((px, py))?;
    }
    BrokerHeld::send_raw(&[mouse(flag, delta as u32)])
}

pub(crate) fn broker_type_text(text: &str) -> Result<(), String> {
    if text.is_empty() || text.chars().count() > MAX_TYPED_CHARS {
        return Err("Expected 1 to 4000 characters".into());
    }
    let all_inputs = build_type_text_inputs(text);
    for chunk in all_inputs.chunks(128) {
        BrokerHeld::send_raw(chunk)?;
    }
    Ok(())
}

pub(crate) fn broker_press_keys(keys: &str, hold_ms: u64) -> Result<(), String> {
    let strokes = keys
        .split(',')
        .map(|s| parse_combo(s).ok_or_else(|| format!("Unknown key in {s}")))
        .collect::<Result<Vec<_>, _>>()?;
    if strokes.is_empty() || strokes.len() > 32 {
        return Err("Expected 1 to 32 chords".into());
    }
    let hold_dur = Duration::from_millis(hold_ms.min(2000));
    let mut held = BrokerHeld::new();
    for (i, (mods, key)) in strokes.into_iter().enumerate() {
        if i != 0 {
            std::thread::sleep(Duration::from_millis(16));
        }
        for m in mods {
            held.down(vk_input(m, false), vk_input(m, true))?;
        }
        held.down(vk_input(key, false), vk_input(key, true))?;
        if !hold_dur.is_zero() {
            std::thread::sleep(hold_dur);
        }
        held.release()?;
    }
    Ok(())
}

async fn activate_hwnd_for_input(hwnd_raw: usize, data_dir: &std::path::Path) -> Result<(), String> {
    let hwnd = HWND(hwnd_raw as *mut _);
    if !target::current_process_elevated() && !hwnd.0.is_null() && target::is_window_elevated(hwnd)
    {
        let dir = data_dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            crate::elevated_broker::window_action(
                &dir,
                hwnd_raw as u64,
                "focus",
                None,
                None,
                None,
                None,
                None,
                None,
                false,
            )
        })
        .await
        .map_err(|e| e.to_string())?
    } else {
        tokio::task::spawn_blocking(move || target::activate_window(HWND(hwnd_raw as *mut _)))
            .await
            .map_err(|e| e.to_string())?
    }
}

pub async fn run(id: &str, a: Value, ctx: &ToolContext) -> Result<Value, String> {
    let has_window_selector = a.get("window_id").is_some()
        || a.get("window_title").is_some()
        || a.get("process_name").is_some();
    if has_window_selector {
        let is_bg = a["background"] == true;
        let reveal = a["reveal"].as_bool().unwrap_or(!is_bg);
        let win = if is_bg || reveal {
            target::select_any(&a, ctx)?
        } else {
            target::select(&a, ctx)?
        };
        let mut out = run_bound(id, a, ctx, Some(&win)).await?;
        out["window_id"] = json!(win.id);
        return Ok(out);
    }
    run_bound(id, a, ctx, None).await
}

fn parse_background_keys_arg(a: &Value) -> Result<Vec<String>, String> {
    let items: Vec<String> = if let Some(s) = a["keys"].as_str() {
        s.split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    } else if let Some(arr) = a["keys"].as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            let s = v
                .as_str()
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .ok_or("Invalid key entry in 'keys' array")?;
            out.push(s.to_string());
        }
        out
    } else {
        return Err("Missing keys".into());
    };
    if items.is_empty() || items.len() > 32 {
        return Err("Expected 1 to 32 keys".into());
    }
    for k in &items {
        let is_mod = matches!(
            k.to_ascii_lowercase().as_str(),
            "ctrl"
                | "control"
                | "lctrl"
                | "rctrl"
                | "alt"
                | "lalt"
                | "ralt"
                | "shift"
                | "lshift"
                | "rshift"
                | "win"
                | "windows"
                | "super"
                | "meta"
                | "lwin"
                | "rwin"
        );
        if !is_mod && parse_combo(k).is_none() {
            return Err(format!("Unknown key in {k}"));
        }
    }
    Ok(items)
}

async fn run_background_input(
    id: &str,
    a: Value,
    ctx: &ToolContext,
    bound: Option<&target::Window>,
    opts: InputOptions,
) -> Result<Value, String> {
    if !matches!(
        id,
        "desktop_click" | "desktop_move_mouse" | "desktop_type_text" | "desktop_press_keys"
    ) {
        return Err(format!("{id} does not support background=true."));
    }
    crate::elevated_broker::set_default_data_dir(&ctx.data_dir);
    let original = capture::stamp();
    let observe = a["observe"] == true;
    if observe && !ctx.settings.is_tool_enabled("desktop_screenshot", true) {
        return Err("Desktop screenshots disabled".into());
    }

    let keyboard = is_keyboard_tool(id);
    if !keyboard
        && !matches!(
            a.get("coord_space").and_then(Value::as_str),
            None | Some("screen" | "screenshot" | "normalized")
        )
    {
        return Err("Unknown coordinate space".into());
    }

    let has_mark_arg = !keyboard && a.get("mark").is_some();
    if has_mark_arg && (a.get("x").is_some() || a.get("y").is_some()) {
        return Err("Specify mark or x/y coordinates separately".into());
    }

    let uses_coords = match id {
        "desktop_move_mouse" => !has_mark_arg,
        "desktop_click" => a.get("x").is_some() || a.get("y").is_some(),
        _ => false,
    };
    let needs_frame = !keyboard
        && (matches!(
            a.get("coord_space").and_then(Value::as_str),
            Some("screenshot" | "normalized")
        ) || has_mark_arg
            || (uses_coords && control::explicit().is_some()));
    let frame = if needs_frame {
        if let Some(f) = opts.frame_override.clone() {
            Some(f)
        } else {
            Some(Frame::latest("desktop", &original)?)
        }
    } else {
        None
    };

    let resolved_mark: Option<MarkTarget> = if let Some(hint) = opts.mark_hint.clone() {
        Some(hint)
    } else if has_mark_arg {
        let mark_id = a["mark"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n >= 1)
            .ok_or("Invalid mark id (expected integer >= 1).")?;
        let f = frame
            .as_ref()
            .ok_or("No current frame for mark resolution. Run desktop_observe first.")?;
        Some(
            f.resolve_mark(mark_id)
                .ok_or_else(|| {
                    format!(
                        "Unknown mark [{mark_id}] on current frame ({} marks available). Run desktop_observe to refresh marks.",
                        f.marks_len()
                    )
                })?
                .clone(),
        )
    } else {
        None
    };

    let window_frame = frame.as_ref().and_then(|f| f.window.as_ref());
    let bound = bound.or_else(|| window_frame.map(|(w, _)| w));

    let button_name = a["button"].as_str().unwrap_or("left").to_string();
    if id == "desktop_click" && !matches!(button_name.as_str(), "left" | "right" | "middle") {
        return Err("Unknown mouse button".into());
    }
    let has_click_modifiers = if let Some(m) = a["modifiers"].as_str() {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            if parse_combo(&format!("{trimmed}+a")).is_none() {
                return Err("Unknown modifier".into());
            }
            true
        } else {
            false
        }
    } else {
        false
    };

    let click_hold_ms = if id == "desktop_click" {
        crate::background_input::clamp_hold_ms(a["hold_ms"].as_u64().unwrap_or(0))
    } else {
        0
    };
    let clicks = if id == "desktop_click" {
        a.get("clicks")
            .and_then(Value::as_u64)
            .map(|c| c.clamp(1, 3) as u32)
            .unwrap_or(if a["double"] == true { 2 } else { 1 })
    } else {
        1
    };

    let text_owned = if id == "desktop_type_text" {
        let text = a["text"].as_str().unwrap_or_default();
        if text.is_empty() || text.chars().count() > MAX_TYPED_CHARS {
            return Err("Expected 1 to 4000 characters".into());
        }
        text.to_string()
    } else {
        String::new()
    };

    let keys_vec = if id == "desktop_press_keys" {
        parse_background_keys_arg(&a)?
    } else {
        Vec::new()
    };

    let target_pt: Option<(i32, i32)> = if keyboard {
        None
    } else if id == "desktop_click"
        && a["target"].is_string()
        && bound.is_some()
        && a.get("x").is_none()
        && a.get("y").is_none()
        && resolved_mark.is_none()
    {
        Some(target::refresh_point(bound.unwrap(), &a).await?)
    } else if let Some(mt) = &resolved_mark
        && a.get("x").is_none()
        && a.get("y").is_none()
    {
        Some((mt.center[0], mt.center[1]))
    } else if id == "desktop_click"
        && a.get("x").is_none()
        && a.get("y").is_none()
        && a["current_position"] == true
    {
        Some(cursor()?)
    } else {
        Some(point(&a, "x", "y", frame.as_ref())?)
    };

    // Resolve target window HWND (required for Level 4 PostMessage background input).
    let target_hwnd = if let Some(w) = bound {
        w.check_exists()?;
        w.handle()
    } else if let Some(mt) = &resolved_mark
        && mt.hwnd != 0
    {
        HWND(mt.hwnd as *mut _)
    } else if let Some(pt) = target_pt {
        let h = target_hwnd_at(pt);
        if !h.0.is_null() && !target::is_own_process_window(h) {
            h
        } else {
            return Err("Background input requires a target window (pass window_id, window_title, process_name, or a point over a non-Gestu window).".into());
        }
    } else {
        return Err("Background input requires a target window (pass window_id, window_title, or process_name).".into());
    };

    if target_hwnd.0.is_null()
        || !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(target_hwnd)).as_bool() }
    {
        return Err("Target window closed or no longer exists.".into());
    }
    let target_hwnd_u64 = target_hwnd.0 as usize as u64;
    let target_title = target::window_title(target_hwnd);

    // Enforce Gestu's built-in confirmation/safety gate before dispatching background input.
    if opts.require_confirm {
        let detail = if id == "desktop_type_text" {
            format!(
                "{} characters (background) into '{}' (hwnd=0x{:x})",
                text_owned.chars().count(),
                target_title,
                target_hwnd_u64
            )
        } else {
            format!(
                "{} (background) in '{}' (hwnd=0x{:x})",
                a, target_title, target_hwnd_u64
            )
        };
        let label = match target_pt {
            Some((px, py)) if id == "desktop_click" => format!("{id} (background) at ({px}, {py})"),
            _ => format!("{id} (background)"),
        };
        if !confirm_desktop(ctx, &label, &detail).await {
            return Err("Desktop action declined".into());
        }
    }

    // Background input bypasses InputGap and NEVER activates/focuses the window or moves the
    // physical mouse cursor.
    if opts.claim_action {
        control::claim(
            "desktop",
            frame.as_ref(),
            &format!("{id}:bg:0x{target_hwnd_u64:x}:{target_pt:?}:{click_hold_ms}"),
        )?;
    } else {
        control::check()?;
    }

    if id == "desktop_click" && has_click_modifiers {
        let note = "Modifier-key clicks cannot be reliably delivered via background PostMessage because Windows applications query live modifier state via GetKeyState/GetAsyncKeyState. Escalate to desktop_ui_action (UIA) or foreground/system input (background=false).";
        let mut out = json!({
            "success": false,
            "background": true,
            "hwnd": target_hwnd_u64,
            "foreground_changed": false,
            "unsupported_framework": "modifier_chord",
            "note": note,
        });
        if let Some(w) = bound {
            out["window_id"] = json!(w.id);
        }
        return Ok(out);
    }

    // Record self-action before AND after dispatch so external-activity watch never false-fires.
    crate::input_watch::record_agent_window_action(target_hwnd_u64);
    let elevated = crate::elevated_broker::hwnd_requires_elevation(target_hwnd_u64);
    let data_dir = ctx.data_dir.clone();
    let id_owned = id.to_string();
    let button_worker = button_name.clone();
    let text_worker = text_owned.clone();
    let keys_worker = keys_vec.clone();

    let outcome = tokio::task::spawn_blocking(move || match id_owned.as_str() {
        "desktop_click" => {
            let (px, py) = target_pt.ok_or_else(|| "Missing click coordinates".to_string())?;
            if elevated {
                crate::elevated_broker::bg_click(
                    &data_dir,
                    target_hwnd_u64,
                    px,
                    py,
                    &button_worker,
                    clicks,
                    click_hold_ms,
                )
            } else {
                crate::background_input::bg_click(
                    target_hwnd_u64,
                    px,
                    py,
                    &button_worker,
                    clicks,
                    click_hold_ms,
                )
            }
        }
        "desktop_move_mouse" => {
            let (px, py) = target_pt.ok_or_else(|| "Missing move coordinates".to_string())?;
            if elevated {
                crate::elevated_broker::bg_move(&data_dir, target_hwnd_u64, px, py)
            } else {
                crate::background_input::bg_move(target_hwnd_u64, px, py)
            }
        }
        "desktop_type_text" => {
            if elevated {
                crate::elevated_broker::bg_type_text(&data_dir, target_hwnd_u64, &text_worker)
            } else {
                crate::background_input::bg_type_text(target_hwnd_u64, &text_worker)
            }
        }
        "desktop_press_keys" => {
            if elevated {
                crate::elevated_broker::bg_press_keys(&data_dir, target_hwnd_u64, keys_worker)
            } else {
                crate::background_input::bg_press_keys(target_hwnd_u64, &keys_worker)
            }
        }
        _ => Err(format!("{id_owned} does not support background=true.")),
    })
    .await
    .map_err(|e| e.to_string())??;

    crate::input_watch::record_agent_window_action(target_hwnd_u64);
    crate::input_watch::watch_window(target_hwnd_u64, &target_title);

    let note = outcome.note.clone().or_else(|| {
        outcome.unsupported_framework.as_ref().map(|fw| {
            format!(
                "Background PostMessage input is unsupported for '{fw}'. Escalate to desktop_ui_action (UIA) or foreground/system input (background=false)."
            )
        })
    });

    let mut out = json!({
        "success": outcome.dispatched,
        "background": true,
        "delivery": if elevated { "elevated_broker_background" } else { "background_post_message" },
        "hwnd": outcome.hwnd,
        "foreground_changed": outcome.foreground_changed,
        "unsupported_framework": outcome.unsupported_framework,
        "note": note,
    });
    if let Some(w) = bound {
        out["window_id"] = json!(w.id);
    }
    if id == "desktop_click" && click_hold_ms > 0 {
        out["hold_ms"] = json!(click_hold_ms);
    }
    if let Some((px, py)) = target_pt {
        out["x"] = json!(px);
        out["y"] = json!(py);
    }
    if let Some(mt) = &resolved_mark {
        out["mark"] = json!(mt.id);
        out["control_name"] = json!(mt.name);
        out["control_type"] = json!(mt.control_type);
    }
    if observe && outcome.dispatched {
        let mut view = json!({"fresh": true});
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
    Ok(out)
}

pub(crate) async fn run_bound(
    id: &str,
    a: Value,
    ctx: &ToolContext,
    bound: Option<&target::Window>,
) -> Result<Value, String> {
    run_bound_with_options(id, a, ctx, bound, InputOptions::standalone()).await
}

pub(crate) async fn run_bound_with_options(
    id: &str,
    a: Value,
    ctx: &ToolContext,
    bound: Option<&target::Window>,
    opts: InputOptions,
) -> Result<Value, String> {
    if a["background"] == true {
        return run_background_input(id, a, ctx, bound, opts).await;
    }
    crate::elevated_broker::set_default_data_dir(&ctx.data_dir);
    let mut sig = capture::focus();
    let original = capture::stamp();
    let observe = a["observe"] == true;
    if observe && !ctx.settings.is_tool_enabled("desktop_screenshot", true) {
        return Err("Desktop screenshots disabled".into());
    }

    let keyboard = is_keyboard_tool(id);
    if !keyboard
        && !matches!(
            a.get("coord_space").and_then(Value::as_str),
            None | Some("screen" | "screenshot" | "normalized")
        )
    {
        return Err("Unknown coordinate space".into());
    }

    let explicit_window = bound.is_some()
        || a.get("window_id").is_some()
        || a.get("window_title").is_some()
        || a.get("process_name").is_some();
    let reveal = a["reveal"].as_bool().unwrap_or(explicit_window);

    let has_mark_arg = !keyboard && a.get("mark").is_some();
    if has_mark_arg && (a.get("x").is_some() || a.get("y").is_some()) {
        return Err("Specify mark or x/y coordinates separately".into());
    }

    // Keyboard tools NEVER require coord_space or fail because frame_id was passed.
    let uses_coords = match id {
        "desktop_drag" => true,
        "desktop_move_mouse" => !has_mark_arg,
        "desktop_click" | "desktop_scroll" => a.get("x").is_some() || a.get("y").is_some(),
        _ => false,
    };
    let needs_frame = !keyboard
        && (matches!(
            a.get("coord_space").and_then(Value::as_str),
            Some("screenshot" | "normalized")
        ) || has_mark_arg
            || (uses_coords && control::explicit().is_some()));
    let frame = if needs_frame {
        if let Some(f) = opts.frame_override.clone() {
            Some(f)
        } else {
            Some(Frame::latest("desktop", &original)?)
        }
    } else {
        None
    };

    let resolved_mark: Option<MarkTarget> = if let Some(hint) = opts.mark_hint.clone() {
        Some(hint)
    } else if has_mark_arg {
        let mark_id = a["mark"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n >= 1)
            .ok_or("Invalid mark id (expected integer >= 1).")?;
        let f = frame
            .as_ref()
            .ok_or("No current frame for mark resolution. Run desktop_observe first.")?;
        Some(
            f.resolve_mark(mark_id)
                .ok_or_else(|| {
                    format!(
                        "Unknown mark [{mark_id}] on current frame ({} marks available). Run desktop_observe to refresh marks.",
                        f.marks_len()
                    )
                })?
                .clone(),
        )
    } else {
        None
    };

    let window_frame = frame.as_ref().and_then(|f| f.window.as_ref());
    if let Some((w, _)) = window_frame
        && (bound.is_some_and(|win| win != w)
            || (uses_coords
                && opts.mark_hint.is_none()
                && !matches!(
                    a.get("coord_space").and_then(Value::as_str),
                    Some("screenshot" | "normalized")
                )))
    {
        return Err("Use the matching window and screenshot/normalized coordinates".into());
    }
    let bound = bound.or_else(|| window_frame.map(|(w, _)| w));

    let here = cursor()?;
    let deferred_named = id == "desktop_click"
        && a["target"].is_string()
        && bound.is_some()
        && a.get("x").is_none()
        && a.get("y").is_none()
        && resolved_mark.is_none();

    let (mut start, mut end) = match id {
        "desktop_drag" => (
            Some(point(&a, "from_x", "from_y", frame.as_ref())?),
            Some(point(&a, "to_x", "to_y", frame.as_ref())?),
        ),
        "desktop_click" if deferred_named => (None, None),
        "desktop_move_mouse" | "desktop_scroll" | "desktop_click"
            if resolved_mark.is_some() && a.get("x").is_none() && a.get("y").is_none() =>
        {
            let mt = resolved_mark.as_ref().unwrap();
            (Some((mt.center[0], mt.center[1])), None)
        }
        "desktop_scroll" | "desktop_click" if a.get("x").is_none() && a.get("y").is_none() => {
            if id == "desktop_click" && a["current_position"] != true {
                return Err("Supply mark, both x and y, or explicitly request current_position".into());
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

    // Validate window existence/occlusion. When reveal == true, allow covered/minimized/hidden
    // windows through to approval and restore/focus them cleanly after approval.
    if let Some(w) = bound {
        if reveal {
            w.check_exists()?;
        } else {
            w.check()?;
            if !keyboard
                && (start.is_some_and(|p| !w.contains(p)) || end.is_some_and(|p| !w.contains(p)))
            {
                return Err(
                    "Window target covered. Use desktop_ui_action or pass reveal=true.".into(),
                );
            }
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
    let (scroll_flag, delta) = if id == "desktop_scroll" {
        let amount = a["amount"].as_i64().ok_or("Invalid scroll amount")?;
        resolve_scroll_event(amount, a["direction"].as_str())?
    } else {
        (MOUSEEVENTF_WHEEL, 0)
    };

    // Elevated targets are routed through the persistent Elevated Desktop Broker after approval
    // and Agent Cursor telemetry rather than failing early under UIPI.

    let click_hold_ms = if id == "desktop_click" {
        clamp_click_hold_ms(a["hold_ms"].as_u64().unwrap_or(0))
    } else {
        0
    };
    let mut p = start.unwrap_or(here);
    let named = id == "desktop_click" && a["target"].is_string() && bound.is_some();
    let tracked = id == "desktop_click" && control::tracking() && !named;
    let lock = if tracked {
        if !mods.is_empty()
            || a["double"] == true
            || click_hold_ms > 0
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

    let needs_reveal_now = reveal
        && bound.is_some_and(|w| {
            !w.is_visible_and_restored()
                || unsafe { GetForegroundWindow() } != w.handle()
                || (!keyboard && start.is_some_and(|pt| !w.contains(pt)))
        });

    let original_target = if (named && !deferred_named && !needs_reveal_now) || tracked {
        capture::ClickTarget::at(p)
    } else {
        None
    };

    // For bare screen clicks on visible unoccluded windows, revalidate the target through approval.
    let mut target = if id == "desktop_click"
        && start.is_some()
        && !needs_reveal_now
        && (frame.is_none() || window_frame.is_some())
        && mods.is_empty()
    {
        Some(capture::ClickTarget::at(p).ok_or("No visible click target")?)
    } else {
        None
    };

    let mut before = if !needs_reveal_now && (observe || frame.is_some() || target.is_some()) {
        capture::sample(p.0, p.1)
    } else {
        None
    };

    let detail = if id == "desktop_type_text" {
        if let Some(w) = bound {
            format!(
                "{} characters into '{}' ({})",
                text.chars().count(),
                target::window_title(w.handle()),
                w.id
            )
        } else {
            format!(
                "{} characters into {}",
                text.chars().count(),
                read_active_window()["title"]
            )
        }
    } else if let Some(w) = bound {
        format!(
            "{} in window '{}' ({})",
            a,
            target::window_title(w.handle()),
            w.id
        )
    } else {
        format!("{} in {}", a, read_active_window()["title"])
    };

    let label = if id == "desktop_click" && bound.is_some() && start.is_some() {
        format!("{id} at ({}, {})", p.0, p.1)
    } else {
        id.to_owned()
    };

    let fg_before_raw = unsafe { GetForegroundWindow().0 as usize };
    let fg_was_self = target::is_own_process_window(HWND(fg_before_raw as *mut _));
    let pre_approval_hwnd = if fg_before_raw != 0 && !fg_was_self {
        Some(fg_before_raw)
    } else {
        None
    };
    let pre_point_hwnd = if bound.is_none() {
        start.and_then(|pt| {
            let h = target_hwnd_at(pt);
            if !h.0.is_null() && !target::is_own_process_window(h) {
                Some(h.0 as usize)
            } else {
                None
            }
        })
    } else {
        None
    };

    let instant_approval = if opts.require_confirm {
        let approve_started = Instant::now();
        if !confirm_desktop(ctx, &label, &detail).await {
            return Err("Desktop action declined".into());
        }
        let approval_elapsed = approve_started.elapsed();
        let fg_is_self_now = target::is_own_process_window(unsafe { GetForegroundWindow() });
        is_instant_approval(approval_elapsed, fg_was_self, fg_is_self_now)
    } else {
        control::check()?;
        true
    };

    // After approval:
    // - If a bound window is present and reveal == true, activate it whenever it is hidden/minimized,
    //   occluded, not foreground (so side-by-side desktop_click / double-click / menus run on an
    //   active window), or approval involved user interaction (!instant_approval).
    // - If approval involved user interaction (!instant_approval), restore focus to bound (if valid
    //   & visible) or pre_approval_hwnd / pre_point_hwnd, let focus settle, and re-snapshot `sig`.
    let mut did_reveal = false;
    let mut restored_after_approval = false;
    let mut restored_from_hidden = false;
    if let Some(w) = bound {
        let not_visible = !w.is_visible_and_restored();
        let not_foreground = unsafe { GetForegroundWindow() } != w.handle();
        let start_covered = !keyboard && start.is_some_and(|pt| !w.contains(pt));
        let should_activate = if reveal {
            not_visible || not_foreground || start_covered || !instant_approval
        } else {
            !instant_approval && !not_visible && not_foreground
        };
        if should_activate {
            restored_from_hidden = not_visible;
            let hwnd_raw = w.handle().0 as usize;
            activate_hwnd_for_input(hwnd_raw, &ctx.data_dir).await?;
            tokio::time::sleep(Duration::from_millis(40)).await;
            if reveal {
                did_reveal = true;
            }
            restored_after_approval = true;
            sig = capture::focus();
            if restored_from_hidden && !deferred_named && window_frame.is_some() {
                // Re-project window screenshot coordinates after restoring in case window moved.
                let fresh_frame = Frame::latest("desktop", &w.id)?;
                if id == "desktop_drag" {
                    start = Some(point(&a, "from_x", "from_y", Some(&fresh_frame))?);
                    end = Some(point(&a, "to_x", "to_y", Some(&fresh_frame))?);
                } else if uses_coords {
                    start = Some(point(&a, "x", "y", Some(&fresh_frame))?);
                }
                p = start.unwrap_or(here);
            }
            if !keyboard && !deferred_named && start.is_some() {
                // If clicking a restored/revealed window at explicit coordinates, re-sample target now.
                if !w.contains(p) {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                if !w.contains(p) {
                    return Err(
                        "Target point remained covered after revealing the window. Inspect again."
                            .into(),
                    );
                }
                target = capture::ClickTarget::at(p);
                before = if observe {
                    capture::sample(p.0, p.1)
                } else {
                    None
                };
            }
        }
    } else if !instant_approval {
        let restore_hwnd_raw = pre_point_hwnd
            .filter(|&raw| target::is_valid_visible_window(HWND(raw as *mut _)))
            .or_else(|| {
                pre_approval_hwnd
                    .filter(|&raw| target::is_valid_visible_window(HWND(raw as *mut _)))
            });
        if let Some(hwnd_raw) = restore_hwnd_raw {
            let act_res = activate_hwnd_for_input(hwnd_raw, &ctx.data_dir).await;
            if let Err(e) = act_res
                && !target::current_process_elevated()
                && target::is_window_elevated(HWND(hwnd_raw as *mut _))
            {
                return Err(e);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        sig = capture::focus();
        restored_after_approval = true;
        if !keyboard
            && id == "desktop_click"
            && start.is_some()
            && let Some(orig_root) = pre_point_hwnd
        {
            if target_hwnd_at(p).0 as usize != orig_root {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            if target_hwnd_at(p).0 as usize != orig_root {
                return Err(
                    "Click target remained covered after approval. Inspect before continuing."
                        .into(),
                );
            }
            target = capture::ClickTarget::at(p);
        }
        if observe {
            before = capture::sample(p.0, p.1);
        }
    }

    // Reacquire named / tracked targets ONLY when needed:
    // - Skip the redundant 2nd UIA walk on named clicks when approval was instant (< 50ms)
    //   and the window wasn't just restored from hidden/minimized!
    if deferred_named || (named && (!instant_approval || restored_from_hidden)) {
        if let Some(w) = bound {
            p = target::refresh_point(w, &a).await?;
            if let Some(orig) = &original_target
                && !orig.same_root(p)
            {
                return Err("Reacquired target left its window".into());
            }
            if !w.contains(p) {
                if reveal {
                    let hwnd_raw = w.handle().0 as usize;
                    activate_hwnd_for_input(hwnd_raw, &ctx.data_dir).await?;
                    did_reveal = true;
                    sig = capture::focus();
                }
                if !w.contains(p) {
                    return Err("Reacquired target is covered".into());
                }
            }
            start = Some(p);
            target = Some(capture::ClickTarget::at(p).ok_or("Target disappeared")?);
            before = if observe {
                capture::sample(p.0, p.1)
            } else {
                None
            };
        }
    } else if let Some(lock) = lock {
        p = capture::locate(&lock)?;
        if original_target
            .as_ref()
            .is_some_and(|orig| !orig.same_root(p))
            || bound.is_some_and(|w| !w.contains(p))
        {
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
    if !did_reveal && !restored_after_approval {
        check_target()?;
    } else {
        control::check()?;
    }

    if let Some(f) = &frame {
        if let Some((win, b)) = window_frame {
            if !restored_from_hidden && win.bounds()? != *b {
                return Err("Window geometry changed during approval".into());
            }
            f.validate("desktop", &win.id)?;
        } else {
            f.validate("desktop", &capture::stamp())?;
        }
    }

    // Skip pointer-stationary and pre-approval pixel-diff checks when approval involved user
    // interaction (!instant_approval) or window reveal/focus restore, since clicking Approve
    // moves the mouse and temporarily deactivates/dims the target window.
    if should_check_pointer_stationary(did_reveal, restored_after_approval, instant_approval) {
        let now = cursor()?;
        let jitter = if id == "desktop_click" && start.is_some() {
            4
        } else {
            0
        };
        if now.0.abs_diff(here.0).max(now.1.abs_diff(here.1)) > jitter {
            return Err("Pointer moved during approval. Observe again.".into());
        }
    }

    if should_check_before_pixels(
        named,
        tracked,
        did_reveal,
        restored_after_approval,
        instant_approval,
    ) && before.as_ref().is_some_and(|pixels| {
        capture::sample(p.0, p.1).is_none_or(|new| crate::tracking::changed(pixels, &new, 4))
    }) {
        return Err("Target appearance changed during approval. Observe again.".into());
    }

    if !crate::input_watch::is_broker_process() {
        if let Err(busy) = crate::input_watch::wait_for_input_gap_async(
            crate::input_watch::InputGapKind::SystemInput,
        )
        .await
        {
            control::check()?;
            return Err(busy.to_string());
        }
    }

    if opts.claim_action {
        control::claim(
            "desktop",
            frame.as_ref(),
            &format!(
                "{id}:{start:?}:{end:?}:{button:?}:{}:{delta}:{}:{click_hold_ms}",
                scroll_flag.0, a["keys"]
            ),
        )?;
    } else {
        control::check()?;
    }
    if opts.claim_action {
        control::reset_pixels();
    }
    capture::invalidate();

    let (target_hwnd_raw, use_elevated_broker) = {
        let target_hwnd = if let Some(w) = bound {
            w.handle()
        } else if !keyboard {
            target_hwnd_at(p)
        } else {
            unsafe { GetForegroundWindow() }
        };
        let point_elevated = !keyboard && {
            let under = target_hwnd_at(p);
            !under.0.is_null() && target::is_window_elevated(under)
        };
        let end_elevated = end.is_some_and(|pt| {
            let under = target_hwnd_at(pt);
            !under.0.is_null() && target::is_window_elevated(under)
        });
        let fg_elevated = {
            let fg = unsafe { GetForegroundWindow() };
            !fg.0.is_null() && target::is_window_elevated(fg)
        };
        let needs_broker = !target::current_process_elevated()
            && ((!target_hwnd.0.is_null() && target::is_window_elevated(target_hwnd))
                || point_elevated
                || end_elevated
                || (keyboard && fg_elevated));
        (target_hwnd.0 as usize, needs_broker)
    };

    let watch_pid = bound
        .map(|w| w.pid)
        .unwrap_or_else(|| target::pid_for_hwnd(HWND(target_hwnd_raw as *mut _)));
    let track_pid_windows =
        watch_pid != 0 && matches!(id, "desktop_click" | "desktop_press_keys");
    let before_pid_wins = if track_pid_windows {
        target::snapshot_pid_windows(watch_pid)
    } else {
        Vec::new()
    };

    let _control_active = ControlActiveGuard::arm();
    let input_activity = crate::activity::input();

    // Emit 60fps visual Agent Cursor telemetry (Physical mode) with brief capped visual glide.
    let action_visual_label = if let Some(mt) = &resolved_mark {
        let short: String = if !mt.name.trim().is_empty() {
            mt.name.trim().chars().take(28).collect()
        } else {
            mt.control_type.clone()
        };
        format!("[{}] {short}", mt.id)
    } else if let Some(t) = a["target"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        t.chars().take(28).collect()
    } else {
        match id {
            "desktop_click" => {
                if a["double"] == true {
                    "Double-click".to_string()
                } else if a["button"] == "right" {
                    "Right-click".to_string()
                } else {
                    "Click".to_string()
                }
            }
            "desktop_drag" => "Drag".to_string(),
            "desktop_scroll" => "Scroll".to_string(),
            "desktop_move_mouse" => "Move".to_string(),
            _ => String::new(),
        }
    };

    if let Some(mt) = &resolved_mark {
        crate::activity::emit_selection_box(
            mt.rect,
            &action_visual_label,
            Some(mt.id),
            CursorMode::Physical,
        );
    }

    if use_elevated_broker {
        let mut broker_pt = start;
        if let Some(pt) = start {
            let prev_vis = crate::activity::cursor_visual_snapshot().target;
            crate::activity::emit_cursor_move(
                pt.0,
                pt.1,
                &action_visual_label,
                CursorMode::Physical,
            );
            if id != "desktop_move_mouse" && prev_vis != Some([pt.0, pt.1]) {
                let glide_cap = if opts.fast_glide { 45 } else { 95 };
                let glide_ms =
                    u64::from(crate::activity::cursor_visual_snapshot().glide_ms).min(glide_cap);
                if glide_ms > 0 {
                    hold(glide_ms, &sig, false).await?;
                }
            }
        } else if !instant_approval
            && (id == "desktop_click" || (id == "desktop_scroll" && bound.is_none()))
        {
            crate::activity::emit_cursor_move(
                here.0,
                here.1,
                &action_visual_label,
                CursorMode::Physical,
            );
            broker_pt = Some(here);
        } else if id == "desktop_click" || id == "desktop_scroll" {
            crate::activity::emit_cursor_move(
                p.0,
                p.1,
                &action_visual_label,
                CursorMode::Physical,
            );
        }

        if !did_reveal && !restored_after_approval {
            check_target()?;
        } else {
            control::check()?;
        }

        let data_dir = ctx.data_dir.clone();
        let button_name = a["button"].as_str().unwrap_or("left").to_string();
        let modifiers_opt = a["modifiers"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        match id {
            "desktop_click" => {
                let is_double = a["double"] == true;
                let is_right = button_name == "right";
                crate::activity::emit_click_ripple(
                    p.0,
                    p.1,
                    is_double,
                    is_right,
                    CursorMode::Physical,
                );
                let req = crate::elevated_broker::BrokerRequest::Click {
                    x: broker_pt.map(|pt| pt.0),
                    y: broker_pt.map(|pt| pt.1),
                    button: button_name,
                    double: is_double,
                    modifiers: modifiers_opt,
                    hold_ms: (click_hold_ms > 0).then_some(click_hold_ms),
                };
                crate::input_watch::record_agent_input_now();
                let res = tokio::task::spawn_blocking(move || {
                    crate::elevated_broker::execute_input(&data_dir, req)
                })
                .await
                .map_err(|e| e.to_string())?;
                crate::input_watch::record_agent_input_now();
                res?;
            }
            "desktop_drag" => {
                let dest = end.ok_or("Missing drag destination")?;
                let mut trail = DragTrailGuard::start([p.0, p.1]);
                crate::activity::emit_cursor_move(dest.0, dest.1, "Drag", CursorMode::Physical);
                trail.update([dest.0, dest.1]);
                let req = crate::elevated_broker::BrokerRequest::Drag {
                    from_x: p.0,
                    from_y: p.1,
                    to_x: dest.0,
                    to_y: dest.1,
                    button: button_name,
                    modifiers: modifiers_opt,
                };
                crate::input_watch::record_agent_input_now();
                let res = tokio::task::spawn_blocking(move || {
                    crate::elevated_broker::execute_input(&data_dir, req)
                })
                .await
                .map_err(|e| e.to_string())?;
                crate::input_watch::record_agent_input_now();
                trail.finish();
                res?;
            }
            "desktop_move_mouse" => {
                let req = crate::elevated_broker::BrokerRequest::Move { x: p.0, y: p.1 };
                crate::input_watch::record_agent_input_now();
                let res = tokio::task::spawn_blocking(move || {
                    crate::elevated_broker::execute_input(&data_dir, req)
                })
                .await
                .map_err(|e| e.to_string())?;
                crate::input_watch::record_agent_input_now();
                res?;
            }
            "desktop_scroll" => {
                let ticks = a["amount"]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or("Invalid scroll amount")?;
                let direction = a["direction"].as_str().map(str::to_string);
                let req = crate::elevated_broker::BrokerRequest::Scroll {
                    x: broker_pt.map(|pt| pt.0),
                    y: broker_pt.map(|pt| pt.1),
                    direction,
                    ticks,
                };
                crate::input_watch::record_agent_input_now();
                let res = tokio::task::spawn_blocking(move || {
                    crate::elevated_broker::execute_input(&data_dir, req)
                })
                .await
                .map_err(|e| e.to_string())?;
                crate::input_watch::record_agent_input_now();
                res?;
            }
            "desktop_type_text" => {
                let req = crate::elevated_broker::BrokerRequest::TypeText {
                    text: text.to_string(),
                };
                crate::input_watch::record_agent_input_now();
                let res = tokio::task::spawn_blocking(move || {
                    crate::elevated_broker::execute_input(&data_dir, req)
                })
                .await
                .map_err(|e| e.to_string())?;
                crate::input_watch::record_agent_input_now();
                res?;
            }
            "desktop_press_keys" => {
                let keys_str = a["keys"].as_str().ok_or("Missing keys")?.to_string();
                let hold_ms = a["hold_ms"].as_u64().unwrap_or(0).min(2000);
                let req = crate::elevated_broker::BrokerRequest::PressKeys {
                    keys: keys_str,
                    hold_ms,
                };
                crate::input_watch::record_agent_input_now();
                let res = tokio::task::spawn_blocking(move || {
                    crate::elevated_broker::execute_input(&data_dir, req)
                })
                .await
                .map_err(|e| e.to_string())?;
                crate::input_watch::record_agent_input_now();
                res?;
            }
            _ => return Err("Unsupported input".into()),
        }
    } else {
        if let Some(pt) = start {
            let prev_vis = crate::activity::cursor_visual_snapshot().target;
            crate::activity::emit_cursor_move(
                pt.0,
                pt.1,
                &action_visual_label,
                CursorMode::Physical,
            );
            if id != "desktop_move_mouse" && prev_vis != Some([pt.0, pt.1]) {
                let glide_cap = if opts.fast_glide { 45 } else { 95 };
                let glide_ms =
                    u64::from(crate::activity::cursor_visual_snapshot().glide_ms).min(glide_cap);
                if glide_ms > 0 {
                    hold(glide_ms, &sig, false).await?;
                }
            }
            place(pt, target_hwnd_raw)?;
        } else if !instant_approval
            && (id == "desktop_click" || (id == "desktop_scroll" && bound.is_none()))
        {
            // User moved the mouse to click Approve; move back to pre-approval target before clicking.
            crate::activity::emit_cursor_move(
                here.0,
                here.1,
                &action_visual_label,
                CursorMode::Physical,
            );
            place(here, target_hwnd_raw)?;
        } else if id == "desktop_click" || id == "desktop_scroll" {
            crate::activity::emit_cursor_move(
                p.0,
                p.1,
                &action_visual_label,
                CursorMode::Physical,
            );
        }
        let mut held = Held::new(target_hwnd_raw);
        for m in mods {
            held.down(vk_input(m, false), vk_input(m, true))?;
        }
        if !did_reveal && !restored_after_approval {
            check_target()?;
        } else {
            control::check()?;
        }

        match id {
            "desktop_click" | "desktop_drag" => {
                if start.is_some() && cursor()? != p {
                    return Err("Pointer moved".into());
                }
                if let Some(dest) = end {
                    let mut trail = DragTrailGuard::start([p.0, p.1]);
                    held.down(mouse(button.0, 0), mouse(button.1, 0))?;
                    let steps = (((p.0 - dest.0).abs() + (p.1 - dest.1).abs()) / 45).clamp(3, 18);
                    let mut last = p;
                    for i in 1..=steps {
                        // Dragging titlebars, resize borders, or across windows intentionally changes
                        // foreground rect/window; keep control::check() + pointer-takeover check active.
                        hold(6, &sig, false).await?;
                        if cursor()? != last {
                            return Err("Pointer taken over. Drag interrupted.".into());
                        }
                        last = (
                            p.0 + (dest.0 - p.0) * i / steps,
                            p.1 + (dest.1 - p.1) * i / steps,
                        );
                        crate::activity::emit_cursor_move(
                            last.0,
                            last.1,
                            "Drag",
                            CursorMode::Physical,
                        );
                        trail.update([last.0, last.1]);
                        place(last, target_hwnd_raw)?;
                    }
                    trail.finish();
                } else {
                    let is_double = a["double"] == true;
                    let clicks = a
                        .get("clicks")
                        .and_then(Value::as_u64)
                        .map(|c| c.clamp(1, 3) as u32)
                        .unwrap_or(if is_double { 2 } else { 1 });
                    let is_right = a["button"] == "right";
                    crate::activity::emit_click_ripple(
                        p.0,
                        p.1,
                        clicks >= 2,
                        is_right,
                        CursorMode::Physical,
                    );
                    let pair = [mouse(button.0, 0), mouse(button.1, 0)];
                    if click_hold_ms == 0 {
                        let events = pair.repeat(clicks as usize);
                        if let Err(e) = insert(&events, target_hwnd_raw) {
                            let _ = insert(&[pair[1]], target_hwnd_raw);
                            return Err(e);
                        }
                    } else {
                        for click_idx in 0..clicks {
                            if click_idx > 0 {
                                hold(16, &sig, false).await?;
                            }
                            let mut btn_held = Held::new(target_hwnd_raw);
                            btn_held.down(pair[0], pair[1])?;
                            hold(click_hold_ms, &sig, false).await?;
                            btn_held.release()?;
                        }
                    }
                }
            }
            "desktop_scroll" => insert(&[mouse(scroll_flag, delta as u32)], target_hwnd_raw)?,
            "desktop_type_text" => {
                let all_inputs = build_type_text_inputs(text);
                for chunk in all_inputs.chunks(128) {
                    guard(&sig)?;
                    insert(chunk, target_hwnd_raw)?;
                }
            }
            "desktop_press_keys" => {
                for (i, (mods, key)) in strokes.into_iter().enumerate() {
                    if i != 0 {
                        // Allow focus-changing multi-chord hotkeys (e.g. Alt+Tab, Win) unless
                        // the user interrupted control (checked via control::check()).
                        hold(16, &sig, false).await?;
                    }
                    for m in mods {
                        held.down(vk_input(m, false), vk_input(m, true))?;
                    }
                    held.down(vk_input(key, false), vk_input(key, true))?;
                    hold(a["hold_ms"].as_u64().unwrap_or(0).min(2000), &sig, false).await?;
                    held.release()?;
                }
            }
            "desktop_move_mouse" => {}
            _ => return Err("Unsupported input".into()),
        }
        held.release()?;
    }
    if target_hwnd_raw != 0 {
        crate::input_watch::record_agent_window_action(target_hwnd_raw as u64);
        crate::input_watch::watch_window(
            target_hwnd_raw as u64,
            target::window_title(HWND(target_hwnd_raw as *mut _)),
        );
    }
    drop(input_activity);
    drop(_control_active);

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

    let mut out = json!({
        "success": true,
        "delivery": if use_elevated_broker { "elevated_broker" } else { "inserted" },
        "verification": verification,
        "active_window": read_active_window_for(ctx),
    });
    if did_reveal {
        out["revealed"] = json!(true);
    }
    if tracked {
        out["tracked"] = json!(true);
    }
    if id == "desktop_click" && click_hold_ms > 0 {
        out["hold_ms"] = json!(click_hold_ms);
    }
    if let Some(mt) = &resolved_mark {
        out["mark"] = json!(mt.id);
        out["control_name"] = json!(mt.name);
        out["control_type"] = json!(mt.control_type);
    }
    if start.is_some() {
        let (x, y) = end.unwrap_or(p);
        out["x"] = json!(x);
        out["y"] = json!(y);
    }
    if track_pid_windows {
        if expected.is_none() && !observe && opts.claim_action {
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
        let after_pid_wins = target::snapshot_pid_windows(watch_pid);
        let pid_diff =
            target::diff_pid_windows(&before_pid_wins, &after_pid_wins, target_hwnd_raw as u64);
        target::attach_pid_window_diff(&mut out, &pid_diff, ctx);
    }
    if observe {
        let mut view = json!({"fresh": true});
        if out["window_closed"] == true {
            if let Some(parent_id) = out["parent_window"]["window_id"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                view["window_id"] = json!(parent_id);
            }
        } else if let Some(new_id) = out["new_windows"][0]["window_id"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            view["window_id"] = json!(new_id);
        } else if let Some(w) = bound {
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
    fn normalized_coord_space_and_virtual_desktop_abs_coords_map_accurately() {
        let frame = Frame::new(
            "desktop".into(),
            "sig".into(),
            [-1920.0, 100.0, 1920.0, 1080.0],
            [1280, 720],
        );
        assert_eq!(
            point(
                &json!({"x": 0, "y": 0, "coord_space": "normalized"}),
                "x",
                "y",
                Some(&frame)
            )
            .unwrap(),
            (-1920, 100)
        );
        assert_eq!(
            point(
                &json!({"x": 500, "y": 500, "coord_space": "normalized"}),
                "x",
                "y",
                Some(&frame)
            )
            .unwrap(),
            (-960, 640)
        );
        assert_eq!(
            point(
                &json!({"x": 1000, "y": 1000, "coord_space": "normalized"}),
                "x",
                "y",
                Some(&frame)
            )
            .unwrap(),
            (-1, 1179)
        );
        assert!(
            point(
                &json!({"x": 1001, "y": 500, "coord_space": "normalized"}),
                "x",
                "y",
                Some(&frame)
            )
            .is_err()
        );
        assert!(
            point(
                &json!({"x": 500, "y": 500, "coord_space": "normalized"}),
                "x",
                "y",
                None
            )
            .is_err()
        );

        // Single 1920x1080 monitor virtual desktop mapping.
        assert_eq!(
            virtual_desktop_abs_coords(0, 0, 0, 0, 1920, 1080),
            Some((0, 0))
        );
        assert_eq!(
            virtual_desktop_abs_coords(1919, 1079, 0, 0, 1920, 1080),
            Some((65535, 65535))
        );
        let (mid_x, mid_y) = virtual_desktop_abs_coords(960, 540, 0, 0, 1920, 1080).unwrap();
        assert_eq!((i64::from(mid_x) * 1920) / 65536, 960);
        assert_eq!((i64::from(mid_y) * 1080) / 65536, 540);

        // Multi-monitor negative-origin virtual desktop (-1920..1920, span 3840).
        assert_eq!(
            virtual_desktop_abs_coords(-1920, 0, -1920, 0, 3840, 1080),
            Some((0, 0))
        );
        let (zero_x, _) = virtual_desktop_abs_coords(0, 540, -1920, 0, 3840, 1080).unwrap();
        assert_eq!(-1920 + (i64::from(zero_x) * 3840) / 65536, 0);
        assert_eq!(
            virtual_desktop_abs_coords(1919, 1079, -1920, 0, 3840, 1080),
            Some((65535, 65535))
        );
        assert_eq!(virtual_desktop_abs_coords(0, 0, 0, 0, 0, 1080), None);
    }

    #[test]
    fn pairs_and_f() {
        assert!(point(&json!({"x":0}), "x", "y", None).is_err());
        for k in [
            "ctrl+f",
            "ctrl+shift+F",
            "f1",
            "F12",
            "F13",
            "F24",
            "ctrl+s",
            "apps",
            "contextmenu",
            "capslock",
            "numlock",
            "scrolllock",
            "num0",
            "num9",
            "numpad_add",
            "numpad_subtract",
            "numpad_multiply",
            "numpad_divide",
            "numpad_decimal",
            "volume_up",
            "volume_down",
            "volume_mute",
            "media_play_pause",
            "media_next",
            "media_prev",
            "media_stop",
        ] {
            assert!(parse_combo(k).is_some(), "expected '{k}' to parse");
        }
        assert!(parse_combo("F25").is_none());
    }

    #[test]
    fn type_text_maps_newlines_and_tabs_to_virtual_keys() {
        let inputs = build_type_text_inputs("a\r\nb\nc\td");
        // Characters: 'a', '\r\n' (single Enter), 'b', '\n' (Enter), 'c', '\t' (Tab), 'd' => 7 * 2 = 14 events.
        assert_eq!(inputs.len(), 14);
        unsafe {
            // 'a' -> KEYEVENTF_UNICODE
            assert_eq!(inputs[0].Anonymous.ki.wScan, 'a' as u16);
            assert_eq!(inputs[0].Anonymous.ki.dwFlags, KEYEVENTF_UNICODE);
            assert_eq!(
                inputs[1].Anonymous.ki.dwFlags,
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
            );
            // '\r\n' -> single VK_RETURN down/up (no KEYEVENTF_UNICODE)
            assert_eq!(inputs[2].Anonymous.ki.wVk, VK_RETURN);
            assert_eq!(inputs[2].Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(inputs[3].Anonymous.ki.wVk, VK_RETURN);
            assert_eq!(inputs[3].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            // '\n' -> VK_RETURN down/up
            assert_eq!(inputs[6].Anonymous.ki.wVk, VK_RETURN);
            assert_eq!(inputs[7].Anonymous.ki.wVk, VK_RETURN);
            // '\t' -> VK_TAB down/up
            assert_eq!(inputs[10].Anonymous.ki.wVk, VK_TAB);
            assert_eq!(inputs[10].Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(inputs[11].Anonymous.ki.wVk, VK_TAB);
            assert_eq!(inputs[11].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
        }
    }

    #[test]
    fn resolve_scroll_event_supports_vertical_and_horizontal_directions() {
        assert_eq!(
            resolve_scroll_event(3, None).unwrap(),
            (MOUSEEVENTF_WHEEL, 360)
        );
        assert_eq!(
            resolve_scroll_event(-2, None).unwrap(),
            (MOUSEEVENTF_WHEEL, -240)
        );
        assert_eq!(
            resolve_scroll_event(3, Some("up")).unwrap(),
            (MOUSEEVENTF_WHEEL, 360)
        );
        assert_eq!(
            resolve_scroll_event(3, Some("down")).unwrap(),
            (MOUSEEVENTF_WHEEL, -360)
        );
        assert_eq!(
            resolve_scroll_event(-3, Some("down")).unwrap(),
            (MOUSEEVENTF_WHEEL, -360)
        );
        assert_eq!(
            resolve_scroll_event(4, Some("right")).unwrap(),
            (MOUSEEVENTF_HWHEEL, 480)
        );
        assert_eq!(
            resolve_scroll_event(4, Some("left")).unwrap(),
            (MOUSEEVENTF_HWHEEL, -480)
        );
        assert_eq!(
            resolve_scroll_event(-4, Some("left")).unwrap(),
            (MOUSEEVENTF_HWHEEL, -480)
        );
        assert!(resolve_scroll_event(2, Some("diagonal")).is_err());
    }

    #[test]
    fn interactive_approval_skips_pointer_and_pixel_checks() {
        assert!(is_instant_approval(Duration::from_millis(5), false, false));
        assert!(is_instant_approval(Duration::from_millis(5), true, true));
        // Foreground shifted from external app to Gestu -> interactive approval even if fast!
        assert!(!is_instant_approval(Duration::from_millis(10), false, true));
        // User spent >= 50ms -> interactive approval!
        assert!(!is_instant_approval(
            Duration::from_millis(50),
            false,
            false
        ));

        assert!(should_check_pointer_stationary(false, false, true));
        assert!(!should_check_pointer_stationary(false, false, false));
        assert!(!should_check_pointer_stationary(true, false, true));
        assert!(!should_check_pointer_stationary(false, true, true));

        assert!(should_check_before_pixels(false, false, false, false, true));
        assert!(!should_check_before_pixels(
            false, false, false, false, false
        ));
        assert!(!should_check_before_pixels(false, false, true, false, true));
        assert!(!should_check_before_pixels(false, false, false, true, true));
    }

    #[test]
    fn keyboard_tools_are_identified_and_never_require_coord_space() {
        assert!(is_keyboard_tool("desktop_type_text"));
        assert!(is_keyboard_tool("desktop_press_keys"));
        assert!(!is_keyboard_tool("desktop_click"));
        assert!(!is_keyboard_tool("desktop_scroll"));
    }

    #[test]
    fn click_hold_ms_clamps_to_zero_through_five_seconds() {
        assert_eq!(clamp_click_hold_ms(0), 0);
        assert_eq!(clamp_click_hold_ms(350), 350);
        assert_eq!(clamp_click_hold_ms(5000), 5000);
        assert_eq!(clamp_click_hold_ms(5001), 5000);
        assert_eq!(clamp_click_hold_ms(u64::MAX), 5000);
        assert!(click_at_with_hold(None, None, "invalid_btn", 1, None, 100, 0).is_err());
        assert!(click_at_with_hold(None, None, "left", 1, Some("bogusmod"), 100, 0).is_err());
        assert!(broker_click_with_hold(None, None, "invalid_btn", false, None, 100).is_err());
        assert!(broker_click_with_hold(None, None, "left", false, Some("bogusmod"), 100).is_err());
    }

    #[tokio::test]
    async fn keyboard_tools_do_not_fail_coord_space_trap_when_frame_id_passed() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        // Pass a frame_id with invalid empty text -> should hit text validation, NOT
        // "No current frame" or "Use the matching window and screenshot coordinates"!
        let args = json!({"frame_id": "stale-or-window-frame-id", "text": ""});
        let res = crate::control::scope(&ctx, &args, async {
            match run("desktop_type_text", args.clone(), &ctx).await {
                Ok(v) => v,
                Err(e) => json!({"success": false, "error": e}),
            }
        })
        .await;
        assert_eq!(res["error"], "Expected 1 to 4000 characters");

        // Same for desktop_press_keys with a frame_id and invalid key -> hits key parser, NOT frame/coord_space error!
        let key_args = json!({"frame_id": "stale-or-window-frame-id", "keys": "F25"});
        let res2 = crate::control::scope(&ctx, &key_args, async {
            match run("desktop_press_keys", key_args.clone(), &ctx).await {
                Ok(v) => v,
                Err(e) => json!({"success": false, "error": e}),
            }
        })
        .await;
        assert!(
            res2["error"].as_str().unwrap_or("").contains("Unknown key"),
            "unexpected error: {res2}"
        );
    }
}
