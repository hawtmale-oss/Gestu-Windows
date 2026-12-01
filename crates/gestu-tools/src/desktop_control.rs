use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use chrono::Local;
use gestu_llm::stream::ToolSchema;
use image::{ImageBuffer, Rgba, codecs::jpeg::JpegEncoder};
use serde_json::{Value, json};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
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
    GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowTextW, SM_CXSCREEN,
    SM_CYSCREEN, SetCursorPos,
};

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

const MAX_TYPED_CHARS: usize = 4000;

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
            description: "Move the mouse pointer to screen (x, y).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" }
                },
                "required": ["x", "y"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(x) = args.get("x").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "x is required" });
            };
            let Some(y) = args.get("y").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                return json!({ "success": false, "error": "y is required" });
            };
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
            description: "Click mouse button (left, right, middle), optionally at (x, y) or double-click.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "double": { "type": "boolean" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let button = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let double = args.get("double").and_then(|v| v.as_bool()).unwrap_or(false);
            let x = args.get("x").and_then(|v| v.as_i64()).map(|n| n as i32);
            let y = args.get("y").and_then(|v| v.as_i64()).map(|n| n as i32);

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
            description: "Type text into the focused window via Win32 Unicode SendInput (up to 4000 chars).".into(),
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
            description: "Capture the primary Windows desktop to a JPEG inside Gestu's screenshots folder (max 1280px).".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(&'a self, _args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let out_dir = ctx.data_dir.join("screenshots");
            let res = tokio::task::spawn_blocking(move || capture_desktop_jpeg(&out_dir))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            match res {
                Ok((path, w, h)) => json!({
                    "success": true,
                    "path": path.display().to_string(),
                    "width": w,
                    "height": h,
                    "active_window": read_active_window(),
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

fn capture_desktop_jpeg(out_dir: &Path) -> Result<(PathBuf, u32, u32), String> {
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
        let scaled = if w > 1280 || h > 1280 {
            dyn_img.resize(1280, 1280, image::imageops::FilterType::Triangle)
        } else {
            dyn_img
        };
        let out_w = scaled.width();
        let out_h = scaled.height();
        let rgb = scaled.to_rgb8();
        let filename = format!("desktop-{}.jpg", Local::now().format("%Y%m%d-%H%M%S"));
        let out_path: PathBuf = Path::new(out_dir).join(filename);
        let mut file = std::fs::File::create(&out_path).map_err(|e| e.to_string())?;
        let mut encoder = JpegEncoder::new_with_quality(&mut file, 80);
        encoder
            .encode_image(&rgb)
            .map_err(|e| format!("JPEG encode failed: {e}"))?;
        Ok((out_path, out_w, out_h))
    }
}

pub fn desktop_control_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DesktopActiveWindowTool),
        Arc::new(DesktopMoveMouseTool),
        Arc::new(DesktopClickTool),
        Arc::new(DesktopScrollTool),
        Arc::new(DesktopTypeTextTool),
        Arc::new(DesktopPressKeysTool),
        Arc::new(DesktopScreenshotTool),
    ]
}
