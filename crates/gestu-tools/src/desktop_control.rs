use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use image::{ImageBuffer, Rgba, codecs::jpeg::JpegEncoder};
use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::core::BOOL;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_CONTROLTYPE_ID, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_PaneControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME,
    VK_INSERT, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PAUSE, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowTextW,
    IsWindowVisible, SM_CXSCREEN, SM_CYSCREEN, SetCursorPos,
};

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

const MAX_TYPED_CHARS: usize = 4000;
const SCREENSHOT_MAX_DIM: i32 = 1280;

/// Maps `(x, y)` into physical Win32 screen coordinates. When `coord_space == "screenshot"`,
/// converts coordinates read off a `desktop_screenshot` JPEG (max 1280px) back to native
/// `SM_CXSCREEN × SM_CYSCREEN` pixels.
fn resolve_screen_coords(x: i32, y: i32, coord_space: &str) -> (i32, i32) {
    if !coord_space.eq_ignore_ascii_case("screenshot") {
        return (x, y);
    }
    unsafe {
        let sw = GetSystemMetrics(SM_CXSCREEN).max(1);
        let sh = GetSystemMetrics(SM_CYSCREEN).max(1);
        let (iw, ih) = screenshot_scaled_dims(sw, sh);
        let sx = ((x as f64) * (sw as f64) / (iw as f64)).round() as i32;
        let sy = ((y as f64) * (sh as f64) / (ih as f64)).round() as i32;
        (sx.clamp(0, sw - 1), sy.clamp(0, sh - 1))
    }
}

fn screenshot_scaled_dims(screen_w: i32, screen_h: i32) -> (u32, u32) {
    let sw = screen_w.max(1) as u32;
    let sh = screen_h.max(1) as u32;
    let max_d = SCREENSHOT_MAX_DIM as u32;
    if sw <= max_d && sh <= max_d {
        return (sw, sh);
    }
    let ratio = (max_d as f64 / sw as f64).min(max_d as f64 / sh as f64);
    (
        ((sw as f64) * ratio).round().max(1.0) as u32,
        ((sh as f64) * ratio).round().max(1.0) as u32,
    )
}

async fn confirm_desktop(ctx: &ToolContext, action_desc: &str, detail: &str) -> bool {
    let Some(gates) = &ctx.gates else {
        return true;
    };
    gates
        .action
        .confirm_action(
            DestructiveActionType::DesktopControl,
            format!("Desktop control: {action_desc}"),
            detail,
            vec![],
            "",
            ctx.conversation_id.clone(),
        )
        .await
}

pub struct DesktopActiveWindowTool;
impl Tool for DesktopActiveWindowTool {
    fn id(&self) -> &'static str { "desktop_active_window" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Report title and screen coordinates of the foreground window.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(&'a self, _args: Value, _ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move { read_active_window() })
    }
}

fn read_active_window() -> Value {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return json!({ "success": false, "error": "No foreground window" });
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        let mut rect = RECT::default();
        let has_rect = GetWindowRect(hwnd, &mut rect).is_ok();
        if has_rect {
            json!({
                "success": true,
                "title": title,
                "left": rect.left,
                "top": rect.top,
                "width": rect.right - rect.left,
                "height": rect.bottom - rect.top,
            })
        } else {
            json!({ "success": true, "title": title })
        }
    }
}

pub struct DesktopMoveMouseTool;
impl Tool for DesktopMoveMouseTool {
    fn id(&self) -> &'static str { "desktop_move_mouse" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Move the mouse pointer to screen (x, y). Pass coord_space='screenshot' to use coordinates directly from desktop_screenshot.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot"] }
                },
                "required": ["x", "y"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(raw_x) = args.get("x").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "x is required" });
            };
            let Some(raw_y) = args.get("y").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "y is required" });
            };
            let coord_space = args.get("coord_space").and_then(|v| v.as_str()).unwrap_or("screen");
            let (x, y) = resolve_screen_coords(raw_x, raw_y, coord_space);
            if !confirm_desktop(ctx, "Move mouse", &format!("({x}, {y})")).await {
                return json!({ "success": false, "error": "User declined desktop_move_mouse." });
            }
            let ok = unsafe { SetCursorPos(x, y).is_ok() };
            json!({ "success": ok, "x": x, "y": y })
        })
    }
}

pub struct DesktopClickTool;
impl Tool for DesktopClickTool {
    fn id(&self) -> &'static str { "desktop_click" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Click mouse button (left, right, middle) on the Windows OS desktop (moves user's physical mouse — for Gestu's built-in browser ALWAYS use `browser_click(x, y)` instead so you never hijack the user's cursor). Pass coord_space='screenshot' when using desktop_screenshot pixel coordinates.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "double": { "type": "boolean" },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot"] }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let button = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let double = args.get("double").and_then(|v| v.as_bool()).unwrap_or(false);
            let coord_space = args.get("coord_space").and_then(|v| v.as_str()).unwrap_or("screen");
            let (x, y) = match (
                args.get("x").and_then(|v| v.as_i64()).map(|n| n as i32),
                args.get("y").and_then(|v| v.as_i64()).map(|n| n as i32),
            ) {
                (Some(rx), Some(ry)) => {
                    let (sx, sy) = resolve_screen_coords(rx, ry, coord_space);
                    (Some(sx), Some(sy))
                }
                (ox, oy) => (ox, oy),
            };

            if !confirm_desktop(ctx, &format!("{button} click"), &format!("x={x:?}, y={y:?}, double={double}")).await {
                return json!({ "success": false, "error": "User declined desktop_click." });
            }
            unsafe {
                if let (Some(cx), Some(cy)) = (x, y) {
                    let _ = SetCursorPos(cx, cy);
                }
                let (down, up) = match button {
                    "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                    _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                };
                let clicks = if double { 2 } else { 1 };
                for _ in 0..clicks {
                    let inputs = [
                        INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: down, ..Default::default() } } },
                        INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: up, ..Default::default() } } },
                    ];
                    SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
            }
            json!({ "success": true, "button": button, "clicks": if double { 2 } else { 1 } })
        })
    }
}

pub struct DesktopScrollTool;
impl Tool for DesktopScrollTool {
    fn id(&self) -> &'static str { "desktop_scroll" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Scroll the mouse wheel (positive up, negative down).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "amount": { "type": "integer" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" }
                },
                "required": ["amount"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(amount) = args.get("amount").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "amount is required" });
            };
            if !confirm_desktop(ctx, "Scroll", &format!("amount={amount}")).await {
                return json!({ "success": false, "error": "User declined desktop_scroll." });
            }
            unsafe {
                if let (Some(cx), Some(cy)) = (
                    args.get("x").and_then(|v| v.as_i64()).map(|n| n as i32),
                    args.get("y").and_then(|v| v.as_i64()).map(|n| n as i32),
                ) {
                    let _ = SetCursorPos(cx, cy);
                }
                let input = [INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            mouseData: (amount * 120) as u32,
                            dwFlags: MOUSEEVENTF_WHEEL,
                            ..Default::default()
                        },
                    },
                }];
                SendInput(&input, std::mem::size_of::<INPUT>() as i32);
            }
            json!({ "success": true, "amount": amount })
        })
    }
}

pub struct DesktopTypeTextTool;
impl Tool for DesktopTypeTextTool {
    fn id(&self) -> &'static str { "desktop_type_text" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Type text into an external focused Windows app via Win32 Unicode SendInput (up to 4000 chars; steals user's keyboard — for Gestu's built-in browser ALWAYS use `browser_type` instead).".into(),
            parameters: json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(text) = args.get("text").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                return json!({ "success": false, "error": "text is required" });
            };
            if text.chars().count() > MAX_TYPED_CHARS {
                return json!({ "success": false, "error": format!("text exceeds {MAX_TYPED_CHARS} characters") });
            }
            if !confirm_desktop(ctx, "Type text", &text.chars().take(80).collect::<String>()).await {
                return json!({ "success": false, "error": "User declined desktop_type_text." });
            }
            let mut inputs = Vec::new();
            for unit in text.encode_utf16() {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE,
                            ..Default::default()
                        },
                    },
                });
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            ..Default::default()
                        },
                    },
                });
            }
            unsafe {
                SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
            json!({ "success": true, "chars": text.chars().count() })
        })
    }
}

pub struct DesktopPressKeysTool;
impl Tool for DesktopPressKeysTool {
    fn id(&self) -> &'static str { "desktop_press_keys" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Press key combinations like 'ctrl+s', 'alt+tab', or comma-separated chords.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "keys": { "type": "string" } },
                "required": ["keys"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(keys) = args.get("keys").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
                return json!({ "success": false, "error": "keys is required" });
            };
            let mut strokes = Vec::new();
            for combo in keys.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let Some(st) = parse_combo(combo) else {
                    return json!({ "success": false, "error": format!("Unknown key in '{combo}'") });
                };
                strokes.push(st);
            }
            if strokes.is_empty() {
                return json!({ "success": false, "error": "keys is required" });
            }
            if !confirm_desktop(ctx, "Press keys", keys).await {
                return json!({ "success": false, "error": "User declined desktop_press_keys." });
            }
            unsafe {
                for (mods, key) in &strokes {
                    let mut seq = Vec::new();
                    for &m in mods {
                        seq.push(vk_input(m, false));
                    }
                    seq.push(vk_input(*key, false));
                    seq.push(vk_input(*key, true));
                    for &m in mods.iter().rev() {
                        seq.push(vk_input(m, true));
                    }
                    SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
                    std::thread::sleep(std::time::Duration::from_millis(35));
                }
            }
            json!({ "success": true, "strokes": strokes.len() })
        })
    }
}

fn vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if key_up { KEYEVENTF_KEYUP } else { Default::default() },
                ..Default::default()
            },
        },
    }
}

fn parse_combo(combo: &str) -> Option<(Vec<VIRTUAL_KEY>, VIRTUAL_KEY)> {
    let parts: Vec<&str> = combo.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let key = resolve_vk(parts.last()?)?;
    let mut mods = Vec::new();
    for &p in &parts[..parts.len() - 1] {
        let m = match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => VK_CONTROL,
            "shift" => VK_SHIFT,
            "alt" => VK_MENU,
            "win" | "windows" | "super" | "meta" => VK_LWIN,
            _ => return None,
        };
        mods.push(m);
    }
    Some((mods, key))
}

fn resolve_vk(name: &str) -> Option<VIRTUAL_KEY> {
    match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => Some(VK_RETURN),
        "tab" => Some(VK_TAB),
        "escape" | "esc" => Some(VK_ESCAPE),
        "space" => Some(VK_SPACE),
        "backspace" => Some(VK_BACK),
        "delete" => Some(VK_DELETE),
        "insert" => Some(VK_INSERT),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "pageup" => Some(VK_PRIOR),
        "pagedown" => Some(VK_NEXT),
        "up" => Some(VK_UP),
        "down" => Some(VK_DOWN),
        "left" => Some(VK_LEFT),
        "right" => Some(VK_RIGHT),
        "printscreen" => Some(VK_SNAPSHOT),
        "pause" => Some(VK_PAUSE),
        "win" | "windows" => Some(VK_LWIN),
        s if s.starts_with('f') => {
            let n: u16 = s[1..].parse().ok()?;
            (1..=12).contains(&n).then_some(VIRTUAL_KEY(VK_F1.0 + n - 1))
        }
        s if s.len() == 1 => {
            let ch = s.chars().next()?;
            let upper = ch.to_ascii_uppercase();
            if upper.is_ascii_alphanumeric() {
                Some(VIRTUAL_KEY(upper as u16))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub struct DesktopScreenshotTool;
impl Tool for DesktopScreenshotTool {
    fn id(&self) -> &'static str { "desktop_screenshot" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Capture the primary Windows desktop to a JPEG (max 1280px) and attach it for vision models, reporting both native physical screen resolution and image scale. Supports optional region crop + zoom (`x`, `y`, `width`, `height`, `zoom: 1.5..4`, `grid_overlay: true`) at full native physical resolution, or `image_path` to zoom into any saved/attached image.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "wait_ms": { "type": "integer", "description": "Optional delay in milliseconds (0..10000, default 0) before capturing" },
                    "x": { "type": "number", "description": "Optional physical screen X (or image X with image_path) to zoom/crop" },
                    "y": { "type": "number", "description": "Optional physical screen Y (or image Y with image_path) to zoom/crop" },
                    "width": { "type": "number", "description": "Optional crop width (defaults to centered 420px box if omitted)" },
                    "height": { "type": "number", "description": "Optional crop height (defaults to centered 280px box if omitted)" },
                    "zoom": { "type": "number", "description": "Zoom scale factor 1.0..4.0 (default 2.0 when cropping)" },
                    "grid_overlay": { "type": "boolean", "description": "Draw physical coordinate grid lines + labels (default true when zooming)" },
                    "image_path": { "type": "string", "description": "Optional path to an existing image file to crop & zoom directly" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let out_dir = ctx.data_dir.join("screenshots");
            let x = args.get("x").and_then(|v| v.as_f64());
            let y = args.get("y").and_then(|v| v.as_f64());
            let width = args.get("width").and_then(|v| v.as_f64()).filter(|&v| v > 0.0);
            let height = args.get("height").and_then(|v| v.as_f64()).filter(|&v| v > 0.0);
            let zoom = args
                .get("zoom")
                .and_then(|v| v.as_f64())
                .unwrap_or(2.0)
                .clamp(1.0, 4.0);

            if let Some(img_path_str) = args
                .get("image_path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let src = PathBuf::from(img_path_str);
                let grid = args
                    .get("grid_overlay")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                return match crate::browser::zoom_image_file(
                    &src,
                    &out_dir,
                    x.unwrap_or(0.0),
                    y.unwrap_or(0.0),
                    width,
                    height,
                    zoom,
                    grid,
                ) {
                    Ok(v) => v,
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            if wait_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            }
            let region = match (x, y) {
                (Some(rx), Some(ry)) => Some((rx, ry, width, height, zoom)),
                _ => None,
            };
            let grid_overlay = args
                .get("grid_overlay")
                .and_then(|v| v.as_bool())
                .unwrap_or(region.is_some());
            let (overview_max_dim, overview_quality) = ctx.settings.vision_overview_spec();
            let res = tokio::task::spawn_blocking(move || {
                capture_desktop_jpeg_with_options(
                    &out_dir,
                    region,
                    grid_overlay,
                    overview_max_dim,
                    overview_quality,
                )
            })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            match res {
                Ok(cap) => {
                    let mut out = json!({
                        "success": true,
                        "path": cap.path.display().to_string(),
                        "_inline_image_path": cap.path.display().to_string(),
                        "width": cap.image_w,
                        "height": cap.image_h,
                        "screen_width": cap.screen_w,
                        "screen_height": cap.screen_h,
                        "scale_x": (cap.screen_w as f64) / (cap.image_w.max(1) as f64),
                        "scale_y": (cap.screen_h as f64) / (cap.image_h.max(1) as f64),
                        "grid_overlay": grid_overlay,
                        "active_window": read_active_window(),
                    });
                    if let Some((cx, cy, cw, ch)) = cap.clip
                        && let Some(obj) = out.as_object_mut()
                    {
                        obj.insert("zoomed".into(), json!(true));
                        obj.insert("clip_x".into(), json!(cx));
                        obj.insert("clip_y".into(), json!(cy));
                        obj.insert("clip_width".into(), json!(cw));
                        obj.insert("clip_height".into(), json!(ch));
                    }
                    out
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

struct CapturedDesktop {
    path: PathBuf,
    image_w: u32,
    image_h: u32,
    screen_w: u32,
    screen_h: u32,
    clip: Option<(u32, u32, u32, u32)>,
}

fn capture_desktop_jpeg_with_options(
    out_dir: &Path,
    region: Option<(f64, f64, Option<f64>, Option<f64>, f64)>,
    grid_overlay: bool,
    overview_max_dim: u32,
    overview_quality: u8,
) -> Result<CapturedDesktop, String> {
    use std::path::{Path, PathBuf};
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        if w <= 0 || h <= 0 {
            return Err("Invalid screen metrics".into());
        }
        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let hbm = CreateCompatibleBitmap(hdc_screen, w, h);
        let old = SelectObject(hdc_mem, hbm.into());
        let blit_ok = BitBlt(hdc_mem, 0, 0, w, h, Some(hdc_screen), 0, 0, SRCCOPY);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = if blit_ok.is_ok() {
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
        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm.into());
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        if lines == 0 {
            return Err("BitBlt/GetDIBits failed".into());
        }
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2); // BGRA -> RGBA
            px[3] = 255;
        }
        let img_buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(w as u32, h as u32, bgra).ok_or("ImageBuffer failed")?;
        let dyn_img = image::DynamicImage::ImageRgba8(img_buf);
        let (scaled, clip_rect) = if let Some((rx, ry, rw, rh, zoom)) = region {
            let centered = rw.is_none() && rh.is_none();
            let cw_f = rw.unwrap_or(420.0).max(24.0);
            let ch_f = rh.unwrap_or(280.0).max(24.0);
            let cx = (if centered { rx - cw_f * 0.5 } else { rx })
                .clamp(0.0, (w - 1) as f64)
                .round() as u32;
            let cy = (if centered { ry - ch_f * 0.5 } else { ry })
                .clamp(0.0, (h - 1) as f64)
                .round() as u32;
            let cw = (cw_f.round() as u32).clamp(16, (w as u32).saturating_sub(cx).max(1));
            let ch = (ch_f.round() as u32).clamp(16, (h as u32).saturating_sub(cy).max(1));
            let cropped = dyn_img.crop_imm(cx, cy, cw, ch);
            let mut tw = ((cw as f64) * zoom.clamp(1.0, 4.0)).round() as u32;
            let mut th = ((ch as f64) * zoom.clamp(1.0, 4.0)).round() as u32;
            if tw > SCREENSHOT_MAX_DIM as u32 || th > SCREENSHOT_MAX_DIM as u32 {
                let ratio = (SCREENSHOT_MAX_DIM as f64) / (tw.max(th) as f64);
                tw = ((tw as f64) * ratio).round().max(1.0) as u32;
                th = ((th as f64) * ratio).round().max(1.0) as u32;
            }
            let out_img = cropped.resize_exact(tw, th, image::imageops::FilterType::Lanczos3);
            (out_img, Some((cx, cy, cw, ch)))
        } else if (w as u32) > overview_max_dim || (h as u32) > overview_max_dim {
            (
                dyn_img.resize(
                    overview_max_dim,
                    overview_max_dim,
                    image::imageops::FilterType::Triangle,
                ),
                None,
            )
        } else {
            (dyn_img, None)
        };
        let out_w = scaled.width();
        let out_h = scaled.height();
        let mut rgb = scaled.to_rgb8();
        if grid_overlay {
            let (ox, oy, sw, sh) = clip_rect
                .map(|(cx, cy, cw, ch)| (cx as f64, cy as f64, cw as f64, ch as f64))
                .unwrap_or((0.0, 0.0, w as f64, h as f64));
            crate::browser::draw_coordinate_grid(&mut rgb, ox, oy, sw, sh);
        }
        let filename = format!(
            "desktop-{}-{}.jpg",
            if clip_rect.is_some() { "zoom" } else { "full" },
            chrono::Utc::now().timestamp_millis()
        );
        let out_path: PathBuf = Path::new(out_dir).join(filename);
        let mut file = std::fs::File::create(&out_path).map_err(|e| e.to_string())?;
        let mut encoder = JpegEncoder::new_with_quality(
            &mut file,
            if clip_rect.is_some() { 90 } else { overview_quality },
        );
        encoder
            .encode_image(&rgb)
            .map_err(|e| format!("JPEG encode failed: {e}"))?;
        Ok(CapturedDesktop {
            path: out_path,
            image_w: out_w,
            image_h: out_h,
            screen_w: w as u32,
            screen_h: h as u32,
            clip: clip_rect,
        })
    }
}

pub struct DesktopDragTool;
impl Tool for DesktopDragTool {
    fn id(&self) -> &'static str { "desktop_drag" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Drag the mouse from (from_x, from_y) to (to_x, to_y) smoothly (for selecting text, resizing, or drag-and-drop).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "from_x": { "type": "integer" },
                    "from_y": { "type": "integer" },
                    "to_x": { "type": "integer" },
                    "to_y": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right"] },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot"] }
                },
                "required": ["from_x", "from_y", "to_x", "to_y"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(fx) = args.get("from_x").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "from_x is required" });
            };
            let Some(fy) = args.get("from_y").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "from_y is required" });
            };
            let Some(tx) = args.get("to_x").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "to_x is required" });
            };
            let Some(ty) = args.get("to_y").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "to_y is required" });
            };
            let button = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let coord_space = args.get("coord_space").and_then(|v| v.as_str()).unwrap_or("screen");
            let (x1, y1) = resolve_screen_coords(fx, fy, coord_space);
            let (x2, y2) = resolve_screen_coords(tx, ty, coord_space);
            if !confirm_desktop(ctx, &format!("Drag ({button})"), &format!("({x1}, {y1}) -> ({x2}, {y2})")).await {
                return json!({ "success": false, "error": "User declined desktop_drag." });
            }
            let (down, up) = if button == "right" {
                (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
            } else {
                (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
            };
            unsafe {
                let _ = SetCursorPos(x1, y1);
                std::thread::sleep(std::time::Duration::from_millis(25));
                let press = [INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: down, ..Default::default() } },
                }];
                SendInput(&press, std::mem::size_of::<INPUT>() as i32);
                let steps = 12;
                for i in 1..=steps {
                    let ix = x1 + ((x2 - x1) * i) / steps;
                    let iy = y1 + ((y2 - y1) * i) / steps;
                    let _ = SetCursorPos(ix, iy);
                    std::thread::sleep(std::time::Duration::from_millis(12));
                }
                let release = [INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: up, ..Default::default() } },
                }];
                SendInput(&release, std::mem::size_of::<INPUT>() as i32);
            }
            json!({ "success": true, "from": [x1, y1], "to": [x2, y2], "button": button })
        })
    }
}

pub struct DesktopUiTreeTool;
impl Tool for DesktopUiTreeTool {
    fn id(&self) -> &'static str { "desktop_ui_tree" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect Windows UI Automation controls (buttons, text fields, menus, tabs, cells) of the foreground window or a window matching window_title, returning exact physical screen click_x/click_y targets.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_title": { "type": "string", "description": "Optional case-insensitive substring of a visible top-level window title (defaults to foreground window)" },
                    "max_depth": { "type": "integer", "description": "Max UI tree depth (default 5, max 8)" },
                    "max_elements": { "type": "integer", "description": "Max controls returned (default 100, max 250)" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let title_filter = args
                .get("window_title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1, 8) as usize;
            let max_elements = args.get("max_elements").and_then(|v| v.as_u64()).unwrap_or(100).clamp(10, 250) as usize;
            tokio::task::spawn_blocking(move || inspect_ui_tree(title_filter.as_deref(), max_depth, max_elements))
                .await
                .unwrap_or_else(|e| json!({ "success": false, "error": e.to_string() }))
        })
    }
}

fn control_type_name(ct: UIA_CONTROLTYPE_ID) -> &'static str {
    match ct {
        x if x == UIA_ButtonControlTypeId => "Button",
        x if x == UIA_EditControlTypeId => "Edit",
        x if x == UIA_MenuItemControlTypeId => "MenuItem",
        x if x == UIA_TabItemControlTypeId => "TabItem",
        x if x == UIA_HyperlinkControlTypeId => "Hyperlink",
        x if x == UIA_ComboBoxControlTypeId => "ComboBox",
        x if x == UIA_CheckBoxControlTypeId => "CheckBox",
        x if x == UIA_RadioButtonControlTypeId => "RadioButton",
        x if x == UIA_ListItemControlTypeId => "ListItem",
        x if x == UIA_TreeItemControlTypeId => "TreeItem",
        x if x == UIA_DataItemControlTypeId => "DataItem",
        x if x == UIA_DocumentControlTypeId => "Document",
        x if x == UIA_TextControlTypeId => "Text",
        x if x == UIA_WindowControlTypeId => "Window",
        x if x == UIA_PaneControlTypeId => "Pane",
        _ => "Control",
    }
}

fn find_window_by_title(needle: &str) -> Option<HWND> {
    struct Search {
        needle_lower: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let state = &mut *(lparam.0 as *mut Search);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut buf = [0u16; 512];
            let len = GetWindowTextW(hwnd, &mut buf);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title.to_ascii_lowercase().contains(&state.needle_lower) {
                    state.found = Some(hwnd);
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
    }
    let mut search = Search {
        needle_lower: needle.to_ascii_lowercase(),
        found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut search as *mut Search) as isize));
    }
    search.found
}

fn walk_uia_node(
    walker: &IUIAutomationTreeWalker,
    el: &IUIAutomationElement,
    depth: usize,
    max_depth: usize,
    max_elements: usize,
    out: &mut Vec<Value>,
) {
    if out.len() >= max_elements {
        return;
    }
    unsafe {
        let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
        let auto_id = el.CurrentAutomationId().map(|b| b.to_string()).unwrap_or_default();
        let ct = el.CurrentControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        let ct_name = control_type_name(ct);
        let enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
        let rect = el.CurrentBoundingRectangle().unwrap_or_default();
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let value = el
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()
            .and_then(|p| p.CurrentValue().ok())
            .map(|b| b.to_string())
            .filter(|s| !s.is_empty());

        let interesting = !name.trim().is_empty()
            || !auto_id.trim().is_empty()
            || value.is_some()
            || matches!(ct_name, "Button" | "Edit" | "MenuItem" | "TabItem" | "ComboBox" | "CheckBox" | "Hyperlink");
        if interesting && w > 0 && h > 0 {
            let mut item = json!({
                "depth": depth,
                "type": ct_name,
                "name": name.chars().take(120).collect::<String>(),
                "click_x": rect.left + w / 2,
                "click_y": rect.top + h / 2,
                "rect": [rect.left, rect.top, w, h],
                "enabled": enabled,
            });
            if !auto_id.is_empty() {
                item["automation_id"] = json!(auto_id);
            }
            if let Some(v) = value {
                item["value"] = json!(v.chars().take(160).collect::<String>());
            }
            out.push(item);
        }
        if depth >= max_depth || out.len() >= max_elements {
            return;
        }
        if let Ok(mut child) = walker.GetFirstChildElement(el) {
            loop {
                walk_uia_node(walker, &child, depth + 1, max_depth, max_elements, out);
                if out.len() >= max_elements {
                    break;
                }
                match walker.GetNextSiblingElement(&child) {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }
}

fn inspect_ui_tree(window_title: Option<&str>, max_depth: usize, max_elements: usize) -> Value {
    unsafe {
        let hwnd = match window_title {
            Some(q) => match find_window_by_title(q) {
                Some(h) => h,
                None => return json!({ "success": false, "error": format!("No visible window matching '{q}'") }),
            },
            None => GetForegroundWindow(),
        };
        if hwnd.0.is_null() {
            return json!({ "success": false, "error": "No target window handle available." });
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..len as usize]);

        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let did_init = hr.is_ok();
        let result = (|| -> Result<Vec<Value>, String> {
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("UI Automation COM init failed: {e}"))?;
            let root = automation
                .ElementFromHandle(hwnd)
                .map_err(|e| format!("ElementFromHandle failed: {e}"))?;
            let walker = automation
                .ControlViewWalker()
                .map_err(|e| format!("ControlViewWalker failed: {e}"))?;
            let mut controls = Vec::new();
            walk_uia_node(&walker, &root, 0, max_depth, max_elements, &mut controls);
            Ok(controls)
        })();
        if did_init {
            CoUninitialize();
        }
        match result {
            Ok(controls) => json!({
                "success": true,
                "window_title": title,
                "screen_width": GetSystemMetrics(SM_CXSCREEN),
                "screen_height": GetSystemMetrics(SM_CYSCREEN),
                "control_count": controls.len(),
                "truncated": controls.len() >= max_elements,
                "controls": controls,
            }),
            Err(e) => json!({ "success": false, "error": e }),
        }
    }
}

pub fn desktop_control_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DesktopActiveWindowTool),
        Arc::new(DesktopUiTreeTool),
        Arc::new(DesktopMoveMouseTool),
        Arc::new(DesktopClickTool),
        Arc::new(DesktopDragTool),
        Arc::new(DesktopScrollTool),
        Arc::new(DesktopTypeTextTool),
        Arc::new(DesktopPressKeysTool),
        Arc::new(DesktopScreenshotTool),
    ]
}
