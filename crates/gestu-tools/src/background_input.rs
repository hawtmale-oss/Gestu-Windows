//! Native Win32 Level 4 true background input (`PostMessageW`) and Level 3 non-activating
//! window restore (`SW_SHOWNOACTIVATE`).
//!
//! Neither mouse nor keyboard operations ever steal foreground focus or move/save/restore
//! the user's physical mouse cursor.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, GetLastError, HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        Input::KeyboardAndMouse::{
            IsWindowEnabled, MAPVK_VK_TO_VSC, MapVirtualKeyW, VIRTUAL_KEY, VK_CONTROL,
            VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RMENU,
            VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_TAB, VkKeyScanW,
        },
        WindowsAndMessaging::{
            CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx,
            GUITHREADINFO, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo,
            GetWindowThreadProcessId, IsChild, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
            RealChildWindowFromPoint, SW_SHOWNOACTIVATE, ShowWindowAsync, WM_CHAR, WM_KEYDOWN,
            WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK,
            WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN,
            WM_RBUTTONUP,
        },
    },
};

use crate::activity::CursorMode;

/// Maximum allowed click-and-hold duration in milliseconds (`0..=5000`).
pub const MAX_BG_HOLD_MS: u64 = 5000;
const MAX_CHILD_WALK_DEPTH: usize = 32;

// Win32 `MK_*` mouse button state flags for `WM_*BUTTON*` wParam.
const MK_LBUTTON_FLAG: usize = 0x0001;
const MK_RBUTTON_FLAG: usize = 0x0002;
const MK_MBUTTON_FLAG: usize = 0x0010;

/// Structured outcome returned by Level 4 background mouse and keyboard operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BgInputOutcome {
    pub dispatched: bool,
    pub hwnd: u64,
    pub foreground_changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported_framework: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Structured outcome returned by Level 3 non-activating restore (`show_window_no_activate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BgShowOutcome {
    pub hwnd: u64,
    pub was_minimized: bool,
    pub restored: bool,
    pub foreground_changed: bool,
}

/// Clamps click-and-hold duration to `0..=5000` milliseconds.
pub const fn clamp_hold_ms(hold_ms: u64) -> u64 {
    if hold_ms > MAX_BG_HOLD_MS {
        MAX_BG_HOLD_MS
    } else {
        hold_ms
    }
}

/// Converts a raw `u64` handle to a Win32 `HWND`.
pub fn hwnd_from_u64(hwnd: u64) -> HWND {
    HWND(hwnd as usize as *mut std::ffi::c_void)
}

/// Reads the Win32 window class name (`GetClassNameW`) for `hwnd`.
pub fn window_class_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// Pure classifier inspecting a Win32 window class name to detect UI frameworks where
/// background `PostMessage` input is ignored or unreliable.
///
/// - **Mouse (`is_keyboard == false`)**: detects `EnableMouseInPointer` frameworks — UWP
///   (`ApplicationFrameWindow`, `Windows.UI.Core.CoreWindow`, `ApplicationFrameInputSinkWindow`),
///   WinUI (`Microsoft.UI.Content.DesktopChildSiteBridge`, `WinUIDesktopWin32WindowClass`,
///   `Windows.UI.Composition.DesktopWindowContentBridge`, `DesktopWindowXamlSource`), and
///   WPF (`HwndWrapper[...`). Allows Chromium/Electron (`Chrome_WidgetWin_*`), standard Win32,
///   Qt, GTK, Scintilla, etc.
/// - **Keyboard (`is_keyboard == true`)**: detects UWP (`ApplicationFrameWindow`,
///   `Windows.UI.Core.CoreWindow`, `ApplicationFrameInputSinkWindow`) where `PostMessage`
///   key delivery is unsupported/unreliable.
pub fn detect_unsupported_bg_framework_for_class(
    class_name: &str,
    is_keyboard: bool,
) -> Option<&'static str> {
    let cls = class_name.trim();
    if cls.is_empty() {
        return None;
    }
    if matches!(
        cls,
        "ApplicationFrameWindow"
            | "Windows.UI.Core.CoreWindow"
            | "ApplicationFrameInputSinkWindow"
    ) {
        return Some("UWP");
    }
    if !is_keyboard {
        if matches!(
            cls,
            "Microsoft.UI.Content.DesktopChildSiteBridge"
                | "WinUIDesktopWin32WindowClass"
                | "Windows.UI.Composition.DesktopWindowContentBridge"
                | "DesktopWindowXamlSource"
        ) {
            return Some("WinUI");
        }
        if cls.starts_with("HwndWrapper[") {
            return Some("WPF");
        }
    }
    None
}

/// Checks whether `hwnd` belongs to a framework where background `PostMessage` mouse or keyboard
/// input is unsupported.
pub fn detect_unsupported_bg_framework(hwnd: HWND, is_keyboard: bool) -> Option<&'static str> {
    if hwnd.0.is_null() {
        return None;
    }
    let class_name = window_class_name(hwnd);
    detect_unsupported_bg_framework_for_class(&class_name, is_keyboard)
}

/// Packs signed 16-bit client coordinates `(x, y)` into a Win32 `LPARAM` (`MAKELPARAM`).
pub fn pack_client_lparam(x: i32, y: i32) -> LPARAM {
    let cx = x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16 as u16 as usize;
    let cy = y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16 as u16 as usize;
    LPARAM((cx | (cy << 16)) as isize)
}

/// Builds the Win32 `lParam` for `WM_KEYDOWN`, `WM_KEYUP`, and `WM_CHAR`:
/// - Bits 0..=15: repeat count = 1
/// - Bits 16..=23: OEM scan code
/// - Bit 24: extended key flag
/// - Bit 30: previous key state (`1` for `WM_KEYUP`, `0` for `WM_KEYDOWN`/`WM_CHAR`)
/// - Bit 31: transition state (`1` for `WM_KEYUP`, `0` for `WM_KEYDOWN`/`WM_CHAR`)
pub fn build_key_lparam(scan_code: u8, is_extended: bool, is_key_up: bool) -> LPARAM {
    let mut bits: usize = 1; // repeat count = 1
    bits |= usize::from(scan_code) << 16;
    if is_extended {
        bits |= 1usize << 24;
    }
    if is_key_up {
        bits |= (1usize << 30) | (1usize << 31);
    }
    LPARAM(bits as isize)
}

fn resolve_child_chain(root_hwnd: HWND, screen_x: i32, screen_y: i32) -> (HWND, i32, i32, Vec<HWND>) {
    if root_hwnd.0.is_null() {
        return (root_hwnd, 0, 0, Vec::new());
    }
    let mut chain = Vec::with_capacity(8);
    let mut current = root_hwnd;
    chain.push(current);

    for _ in 0..MAX_CHILD_WALK_DEPTH {
        let mut client_pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        if !unsafe { ScreenToClient(current, &mut client_pt) }.as_bool() {
            return (current, client_pt.x, client_pt.y, chain);
        }

        let mut child = unsafe {
            ChildWindowFromPointEx(
                current,
                client_pt,
                CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
            )
        };
        if child.0.is_null() || child == current {
            return (current, client_pt.x, client_pt.y, chain);
        }

        // Refine through group boxes / transparent static frames via RealChildWindowFromPoint
        // when it resolves to a distinct visible enabled child.
        let real_child = unsafe { RealChildWindowFromPoint(current, client_pt) };
        if !real_child.0.is_null()
            && real_child != current
            && real_child != child
            && unsafe { IsWindowVisible(real_child).as_bool() }
            && unsafe { IsWindowEnabled(real_child).as_bool() }
        {
            child = real_child;
        }

        if chain.contains(&child) {
            return (current, client_pt.x, client_pt.y, chain);
        }
        chain.push(child);
        current = child;
    }

    let mut client_pt = POINT {
        x: screen_x,
        y: screen_y,
    };
    let _ = unsafe { ScreenToClient(current, &mut client_pt) };
    (current, client_pt.x, client_pt.y, chain)
}

/// Walks down child windows from `root_hwnd` at physical screen point `(screen_x, screen_y)`
/// (bounded to 32 levels and cycle-safe) and returns `(deepest_child_hwnd, client_x, client_y)`.
pub fn resolve_child_at_screen_point(
    root_hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
) -> (HWND, i32, i32) {
    let (target, cx, cy, _) = resolve_child_chain(root_hwnd, screen_x, screen_y);
    (target, cx, cy)
}

fn check_chain_framework(chain: &[HWND], is_keyboard: bool) -> Option<&'static str> {
    for &h in chain {
        if let Some(fw) = detect_unsupported_bg_framework(h, is_keyboard) {
            return Some(fw);
        }
    }
    None
}

fn validate_live_hwnd(hwnd: u64) -> Result<HWND, String> {
    if hwnd == 0 {
        return Err("Target window handle is zero.".into());
    }
    let h = hwnd_from_u64(hwnd);
    if !unsafe { IsWindow(Some(h)).as_bool() } {
        return Err(format!(
            "Target window (hwnd=0x{hwnd:x}) no longer exists."
        ));
    }
    Ok(h)
}

fn post_msg(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Result<(), String> {
    if let Err(err) = unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) } {
        let gle = unsafe { GetLastError() };
        if gle == ERROR_ACCESS_DENIED {
            return Err(format!(
                "PostMessageW(0x{msg:04X}) was blocked by Windows UIPI (Access Denied). Target window may be elevated (Administrator): {err}"
            ));
        }
        return Err(format!(
            "PostMessageW(0x{msg:04X}) failed (Win32 error {}): {err}",
            gle.0
        ));
    }
    Ok(())
}

/// Level 4 background pointer move: posts `WM_MOUSEMOVE` to the deepest child HWND at
/// `(screen_x, screen_y)` without activating the window or moving the physical mouse cursor.
pub fn bg_move(hwnd: u64, screen_x: i32, screen_y: i32) -> Result<BgInputOutcome, String> {
    let root = validate_live_hwnd(hwnd)?;
    let (target, cx, cy, chain) = resolve_child_chain(root, screen_x, screen_y);
    if let Some(fw) = check_chain_framework(&chain, false) {
        return Ok(BgInputOutcome {
            dispatched: false,
            hwnd: target.0 as u64,
            foreground_changed: false,
            unsupported_framework: Some(fw.to_string()),
            note: Some(format!(
                "{fw} uses EnableMouseInPointer and ignores background PostMessage mouse input. Use UIA (desktop_ui_action) or foreground input instead."
            )),
        });
    }

    let fg_before = unsafe { GetForegroundWindow() };
    let lparam = pack_client_lparam(cx, cy);
    crate::activity::emit_cursor_move(screen_x, screen_y, "Background Move", CursorMode::Uia);
    post_msg(target, WM_MOUSEMOVE, WPARAM(0), lparam)?;
    crate::input_watch::record_agent_window_action(hwnd);
    let foreground_changed = unsafe { GetForegroundWindow() } != fg_before;

    Ok(BgInputOutcome {
        dispatched: true,
        hwnd: target.0 as u64,
        foreground_changed,
        unsupported_framework: None,
        note: None,
    })
}

/// Level 4 background mouse click (single/double/triple, optional click-and-hold `hold_ms`
/// clamped to `0..=5000`): posts `WM_MOUSEMOVE` followed by button down/up messages directly
/// to the resolved child HWND without stealing foreground focus or moving the physical cursor.
pub fn bg_click(
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: &str,
    clicks: u32,
    hold_ms: u64,
) -> Result<BgInputOutcome, String> {
    let button_lower = button.trim().to_ascii_lowercase();
    let (down_msg, dblclk_msg, up_msg, mk_flag) = match button_lower.as_str() {
        "left" => (WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, MK_LBUTTON_FLAG),
        "right" => (WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP, MK_RBUTTON_FLAG),
        "middle" => (
            WM_MBUTTONDOWN,
            WM_MBUTTONDBLCLK,
            WM_MBUTTONUP,
            MK_MBUTTON_FLAG,
        ),
        other => {
            return Err(format!(
                "Unknown mouse button '{other}'. Expected left, right, or middle."
            ));
        }
    };

    let clicks = clicks.clamp(1, 3);
    let hold = clamp_hold_ms(hold_ms);

    let root = validate_live_hwnd(hwnd)?;
    let (target, cx, cy, chain) = resolve_child_chain(root, screen_x, screen_y);
    if let Some(fw) = check_chain_framework(&chain, false) {
        return Ok(BgInputOutcome {
            dispatched: false,
            hwnd: target.0 as u64,
            foreground_changed: false,
            unsupported_framework: Some(fw.to_string()),
            note: Some(format!(
                "{fw} uses EnableMouseInPointer and ignores background PostMessage mouse clicks. Use UIA (desktop_ui_action) or foreground input instead."
            )),
        });
    }

    let fg_before = unsafe { GetForegroundWindow() };
    let lparam = pack_client_lparam(cx, cy);

    let visual_label = if clicks >= 2 {
        "Background Double-click"
    } else if button_lower == "right" {
        "Background Right-click"
    } else if hold > 0 {
        "Background Hold"
    } else {
        "Background Click"
    };
    crate::activity::emit_cursor_move(screen_x, screen_y, visual_label, CursorMode::Uia);
    crate::activity::emit_click_ripple(
        screen_x,
        screen_y,
        clicks >= 2,
        button_lower == "right",
        CursorMode::Uia,
    );

    post_msg(target, WM_MOUSEMOVE, WPARAM(0), lparam)?;

    for click_idx in 1..=clicks {
        if click_idx > 1 {
            std::thread::sleep(Duration::from_millis(15));
        }
        let msg_down = if click_idx == 2 { dblclk_msg } else { down_msg };
        post_msg(target, msg_down, WPARAM(mk_flag), lparam)?;

        if hold > 0 {
            let mut remaining = hold;
            while remaining > 0 {
                let slice = remaining.min(50);
                std::thread::sleep(Duration::from_millis(slice));
                remaining -= slice;
                if let Err(err) = crate::control::check() {
                    let _ = post_msg(target, up_msg, WPARAM(0), lparam);
                    return Err(err);
                }
            }
        }

        post_msg(target, up_msg, WPARAM(0), lparam)?;
    }

    crate::input_watch::record_agent_window_action(hwnd);
    let foreground_changed = unsafe { GetForegroundWindow() } != fg_before;

    Ok(BgInputOutcome {
        dispatched: true,
        hwnd: target.0 as u64,
        foreground_changed,
        unsupported_framework: None,
        note: (hold > 0).then(|| format!("Held mouse button for {hold}ms in background")),
    })
}

fn find_keyboard_target_hwnd(root_hwnd: HWND) -> HWND {
    let tid = unsafe { GetWindowThreadProcessId(root_hwnd, None) };
    if tid != 0 {
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(tid, &mut gti) }.is_ok() {
            if !gti.hwndFocus.0.is_null()
                && unsafe { IsWindow(Some(gti.hwndFocus)).as_bool() }
                && (gti.hwndFocus == root_hwnd
                    || unsafe { IsChild(root_hwnd, gti.hwndFocus).as_bool() })
            {
                return gti.hwndFocus;
            }
            if !gti.hwndActive.0.is_null()
                && unsafe { IsWindow(Some(gti.hwndActive)).as_bool() }
                && (gti.hwndActive == root_hwnd
                    || unsafe { IsChild(root_hwnd, gti.hwndActive).as_bool() })
            {
                return gti.hwndActive;
            }
        }
    }
    root_hwnd
}

fn scan_code_for_vk(vk: VIRTUAL_KEY) -> u8 {
    let raw = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) };
    (raw & 0xFF) as u8
}

fn scan_code_for_utf16_unit(unit: u16) -> u8 {
    let encoded = unsafe { VkKeyScanW(unit) };
    if encoded == -1 {
        return 0;
    }
    let vk = (encoded as u16) & 0xFF;
    let raw = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) };
    (raw & 0xFF) as u8
}

fn post_vk_tap(hwnd: HWND, vk: VIRTUAL_KEY) -> Result<(), String> {
    let scan = scan_code_for_vk(vk);
    let ext = crate::desktop_control::is_extended_vk(vk);
    post_msg(
        hwnd,
        WM_KEYDOWN,
        WPARAM(usize::from(vk.0)),
        build_key_lparam(scan, ext, false),
    )?;
    post_msg(
        hwnd,
        WM_KEYUP,
        WPARAM(usize::from(vk.0)),
        build_key_lparam(scan, ext, true),
    )
}

/// Level 4 background text typing: resolves the focused child via `GetGUIThreadInfo` (falling
/// back to `hwnd`) and posts `WM_KEYDOWN`/`WM_KEYUP` for Enter/Tab and `WM_CHAR` with scan-code
/// `lParam` for each UTF-16 code unit without stealing foreground focus.
pub fn bg_type_text(hwnd: u64, text: &str) -> Result<BgInputOutcome, String> {
    if text.is_empty() || text.chars().count() > crate::desktop_control::MAX_TYPED_CHARS {
        return Err(format!(
            "Expected 1 to {} characters",
            crate::desktop_control::MAX_TYPED_CHARS
        ));
    }

    let root = validate_live_hwnd(hwnd)?;
    let target = find_keyboard_target_hwnd(root);
    if let Some(fw) = detect_unsupported_bg_framework(root, true)
        .or_else(|| detect_unsupported_bg_framework(target, true))
    {
        return Ok(BgInputOutcome {
            dispatched: false,
            hwnd: target.0 as u64,
            foreground_changed: false,
            unsupported_framework: Some(fw.to_string()),
            note: Some(format!(
                "{fw} does not reliably support background PostMessage keyboard input. Use UIA (set_value) or foreground input instead."
            )),
        });
    }

    let fg_before = unsafe { GetForegroundWindow() };
    let mut chars = text.chars().peekable();
    let mut utf16_buf = [0u16; 2];

    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                post_vk_tap(target, VK_RETURN)?;
            }
            '\n' => {
                post_vk_tap(target, VK_RETURN)?;
            }
            '\t' => {
                post_vk_tap(target, VK_TAB)?;
            }
            other => {
                for &unit in other.encode_utf16(&mut utf16_buf).iter() {
                    let scan = scan_code_for_utf16_unit(unit);
                    post_msg(
                        target,
                        WM_CHAR,
                        WPARAM(usize::from(unit)),
                        build_key_lparam(scan, false, false),
                    )?;
                }
            }
        }
    }

    crate::input_watch::record_agent_window_action(hwnd);
    let foreground_changed = unsafe { GetForegroundWindow() } != fg_before;

    Ok(BgInputOutcome {
        dispatched: true,
        hwnd: target.0 as u64,
        foreground_changed,
        unsupported_framework: None,
        note: None,
    })
}

fn is_modifier_token(token: &str) -> bool {
    matches!(
        token.trim().to_ascii_lowercase().as_str(),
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
    )
}

fn is_modifier_vk(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedBgKeys {
    Keys(Vec<VIRTUAL_KEY>),
    HasModifiers,
}

fn parse_bg_keys(keys: &[String]) -> Result<ParsedBgKeys, String> {
    if keys.is_empty() || keys.len() > 32 {
        return Err("Expected 1 to 32 keys".into());
    }
    let mut resolved = Vec::with_capacity(keys.len());
    for raw in keys {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Empty key entry".into());
        }
        if is_modifier_token(trimmed) {
            return Ok(ParsedBgKeys::HasModifiers);
        }
        let Some((mods, vk)) = crate::desktop_control::parse_combo(trimmed) else {
            return Err(format!("Unknown key '{trimmed}'"));
        };
        if !mods.is_empty() || is_modifier_vk(vk) {
            return Ok(ParsedBgKeys::HasModifiers);
        }
        resolved.push(vk);
    }
    Ok(ParsedBgKeys::Keys(resolved))
}

/// Level 4 background key presses: posts `WM_KEYDOWN`/`WM_KEYUP` with scan-code, extended-key,
/// and transition bits for single non-modifier keys. If any chord contains modifier keys
/// (`Ctrl`/`Alt`/`Shift`/`Win`), returns a structured `BgInputOutcome` with `dispatched: false`
/// and `unsupported_framework: Some("modifier_chord")` explaining that modifier chords require
/// foreground/system input.
pub fn bg_press_keys(hwnd: u64, keys: &[String]) -> Result<BgInputOutcome, String> {
    let parsed = parse_bg_keys(keys)?;

    let root = validate_live_hwnd(hwnd)?;
    let target = find_keyboard_target_hwnd(root);
    if let Some(fw) = detect_unsupported_bg_framework(root, true)
        .or_else(|| detect_unsupported_bg_framework(target, true))
    {
        return Ok(BgInputOutcome {
            dispatched: false,
            hwnd: target.0 as u64,
            foreground_changed: false,
            unsupported_framework: Some(fw.to_string()),
            note: Some(format!(
                "{fw} does not reliably support background PostMessage keyboard input. Use foreground/system input instead."
            )),
        });
    }

    let vks = match parsed {
        ParsedBgKeys::HasModifiers => {
            return Ok(BgInputOutcome {
                dispatched: false,
                hwnd: target.0 as u64,
                foreground_changed: false,
                unsupported_framework: Some("modifier_chord".to_string()),
                note: Some(
                    "Modifier key chords (Ctrl/Alt/Shift/Win) cannot be reliably delivered via background PostMessage because Windows applications query live modifier state via GetKeyState/GetAsyncKeyState. Use foreground/system input instead."
                        .to_string(),
                ),
            });
        }
        ParsedBgKeys::Keys(vks) => vks,
    };

    let fg_before = unsafe { GetForegroundWindow() };
    for vk in vks {
        post_vk_tap(target, vk)?;
    }

    crate::input_watch::record_agent_window_action(hwnd);
    let foreground_changed = unsafe { GetForegroundWindow() } != fg_before;

    Ok(BgInputOutcome {
        dispatched: true,
        hwnd: target.0 as u64,
        foreground_changed,
        unsupported_framework: None,
        note: None,
    })
}

/// Level 3 non-activating restore: displays or restores a minimized window using
/// `ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE)` without stealing foreground focus.
pub fn show_window_no_activate(hwnd: u64) -> Result<BgShowOutcome, String> {
    let target = validate_live_hwnd(hwnd)?;
    let fg_before = unsafe { GetForegroundWindow() };
    let was_minimized = unsafe { IsIconic(target).as_bool() };

    let ok = unsafe { ShowWindowAsync(target, SW_SHOWNOACTIVATE) };
    if !ok.as_bool() {
        let gle = unsafe { GetLastError() };
        if gle == ERROR_ACCESS_DENIED {
            return Err(
                "ShowWindowAsync(SW_SHOWNOACTIVATE) was blocked by Windows UIPI (Access Denied). Target window may be elevated (Administrator)."
                    .into(),
            );
        }
        return Err(format!(
            "ShowWindowAsync(SW_SHOWNOACTIVATE) failed (Win32 error {}).",
            gle.0
        ));
    }

    if was_minimized {
        std::thread::sleep(Duration::from_millis(25));
    }

    crate::input_watch::record_agent_window_action(hwnd);
    let restored =
        unsafe { !IsIconic(target).as_bool() && IsWindowVisible(target).as_bool() };
    let foreground_changed = unsafe { GetForegroundWindow() } != fg_before;

    Ok(BgShowOutcome {
        hwnd,
        was_minimized,
        restored,
        foreground_changed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F5, VK_RIGHT};

    #[test]
    fn pack_client_lparam_handles_positive_zero_and_negative_coords() {
        let unpack = |lp: LPARAM| -> (i16, i16) {
            let raw = lp.0 as usize;
            ((raw & 0xFFFF) as u16 as i16, ((raw >> 16) & 0xFFFF) as u16 as i16)
        };

        assert_eq!(pack_client_lparam(0, 0).0, 0);
        assert_eq!(pack_client_lparam(123, 456).0, (123 | (456 << 16)) as isize);
        assert_eq!(unpack(pack_client_lparam(123, 456)), (123, 456));

        // Negative signed 16-bit client coordinates must preserve sign bits cleanly without
        // corrupting the high word.
        let neg = pack_client_lparam(-10, -20);
        assert_eq!(unpack(neg), (-10, -20));
        assert_eq!(unpack(pack_client_lparam(-1, 320)), (-1, 320));
        assert_eq!(unpack(pack_client_lparam(500, -32768)), (500, -32768));

        // Out-of-i16-range coordinates clamp safely instead of wrapping.
        assert_eq!(unpack(pack_client_lparam(100_000, -100_000)), (i16::MAX, i16::MIN));
    }

    #[test]
    fn detect_unsupported_bg_framework_distinguishes_mouse_and_keyboard_frameworks() {
        // UWP: unsupported for BOTH mouse and keyboard.
        for uwp in [
            "ApplicationFrameWindow",
            "Windows.UI.Core.CoreWindow",
            "ApplicationFrameInputSinkWindow",
        ] {
            assert_eq!(
                detect_unsupported_bg_framework_for_class(uwp, false),
                Some("UWP"),
                "{uwp} mouse must be flagged UWP"
            );
            assert_eq!(
                detect_unsupported_bg_framework_for_class(uwp, true),
                Some("UWP"),
                "{uwp} keyboard must be flagged UWP"
            );
        }

        // WinUI: unsupported for mouse, allowed for keyboard.
        for winui in [
            "Microsoft.UI.Content.DesktopChildSiteBridge",
            "WinUIDesktopWin32WindowClass",
            "Windows.UI.Composition.DesktopWindowContentBridge",
            "DesktopWindowXamlSource",
        ] {
            assert_eq!(
                detect_unsupported_bg_framework_for_class(winui, false),
                Some("WinUI"),
                "{winui} mouse must be flagged WinUI"
            );
            assert_eq!(
                detect_unsupported_bg_framework_for_class(winui, true),
                None,
                "{winui} keyboard should remain allowed"
            );
        }

        // WPF: unsupported for mouse, allowed for keyboard.
        let wpf = "HwndWrapper[MyApp.exe;;a1b2c3d4-e5f6-7890-1234-567890abcdef]";
        assert_eq!(
            detect_unsupported_bg_framework_for_class(wpf, false),
            Some("WPF")
        );
        assert_eq!(detect_unsupported_bg_framework_for_class(wpf, true), None);

        // Allowed frameworks: Chromium/Electron, standard Win32, Qt, GTK, Scintilla.
        for allowed in [
            "Chrome_WidgetWin_0",
            "Chrome_WidgetWin_1",
            "Chrome_RenderWidgetHostHWND",
            "Notepad",
            "Edit",
            "Button",
            "SysListView32",
            "Scintilla",
            "Qt6QWindowIcon",
            "gdkWindowToplevel",
            "#32770",
        ] {
            assert_eq!(
                detect_unsupported_bg_framework_for_class(allowed, false),
                None,
                "{allowed} mouse must be supported"
            );
            assert_eq!(
                detect_unsupported_bg_framework_for_class(allowed, true),
                None,
                "{allowed} keyboard must be supported"
            );
        }
    }

    #[test]
    fn build_key_lparam_sets_repeat_scan_extended_and_transition_bits() {
        // Regular key down (e.g. Enter scan 0x1C): repeat=1, scan=0x1C, ext=0, prev=0, trans=0.
        let down = build_key_lparam(0x1C, false, false).0 as usize;
        assert_eq!(down, 0x001C_0001);

        // Regular key up: repeat=1, scan=0x1C, ext=0, prev=1 (bit 30), trans=1 (bit 31).
        let up = build_key_lparam(0x1C, false, true).0 as usize;
        assert_eq!(up, 0xC01C_0001);

        // Extended key down (e.g. Right arrow scan 0x4D): bit 24 set.
        let ext_down = build_key_lparam(0x4D, true, false).0 as usize;
        assert_eq!(ext_down, 0x014D_0001);

        // Extended key up: bits 24, 30, 31 all set.
        let ext_up = build_key_lparam(0x4D, true, true).0 as usize;
        assert_eq!(ext_up, 0xC14D_0001);
    }

    #[test]
    fn clamp_hold_ms_and_bg_key_parser_enforce_bounds_and_modifier_rejection() {
        assert_eq!(clamp_hold_ms(0), 0);
        assert_eq!(clamp_hold_ms(250), 250);
        assert_eq!(clamp_hold_ms(5000), 5000);
        assert_eq!(clamp_hold_ms(99_999), 5000);

        // Valid single non-modifier keys parse cleanly.
        assert_eq!(
            parse_bg_keys(&["enter".into(), "f5".into(), "right".into()]).unwrap(),
            ParsedBgKeys::Keys(vec![VK_RETURN, VK_F5, VK_RIGHT])
        );

        // Modifier chords and standalone modifiers are flagged cleanly for foreground fallback.
        for chord in [
            vec!["ctrl+s".to_string()],
            vec!["alt+f4".to_string()],
            vec!["shift+tab".to_string()],
            vec!["win+d".to_string()],
            vec!["ctrl".to_string(), "c".to_string()],
            vec!["win".to_string()],
        ] {
            assert_eq!(
                parse_bg_keys(&chord).unwrap(),
                ParsedBgKeys::HasModifiers,
                "expected modifier rejection for {chord:?}"
            );
        }

        // Empty or unknown keys return Err.
        assert!(parse_bg_keys(&[]).is_err());
        assert!(parse_bg_keys(&["F25".into()]).is_err());

        // Invalid HWND returns Err before touching OS state.
        assert!(bg_move(0, 10, 10).is_err());
        assert!(bg_click(0, 10, 10, "left", 1, 0).is_err());
        assert!(bg_click(0, 10, 10, "invalid_btn", 1, 0).is_err());
        assert!(bg_type_text(0, "hi").is_err());
        assert!(bg_type_text(0, "").is_err());
        assert!(show_window_no_activate(0).is_err());
    }
}
