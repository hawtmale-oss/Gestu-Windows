use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use image::codecs::jpeg::JpegEncoder;
use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_DataItemControlTypeId,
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
use windows::core::BOOL;

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

const MAX_TYPED_CHARS: usize = 4000;
#[path = "capture.rs"]
mod capture;
#[path = "graphics_capture.rs"]
mod graphics;
#[path = "desktop_input.rs"]
mod input;
#[path = "native_action.rs"]
mod native;
#[path = "window_target.rs"]
pub(crate) mod target;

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
    fn id(&self) -> &'static str {
        "desktop_active_window"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Report title and screen coordinates of the foreground window.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        _ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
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
    fn id(&self) -> &'static str {
        "desktop_move_mouse"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Move the mouse pointer to screen (x, y). Pass coord_space='screenshot' to use coordinates directly from desktop_screenshot.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the latest desktop image"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot"] }
                },
                "required": ["x", "y"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            input::run(self.id(), args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

pub struct DesktopClickTool;
impl Tool for DesktopClickTool {
    fn id(&self) -> &'static str {
        "desktop_click"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Click a Windows control once. Supply target and a window title or ID for local inspection and a screen click. Alternatively pass UI Automation click_x/click_y as screen x,y.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the latest desktop image"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "track":{"type":"boolean","description":"For a moving pixel target click its center from one screenshot. Reacquire locally just before input."},
                    "report_expected":{"type":"boolean","description":"With finish and expect_text, return the exact verified text as final answer."},
                    "finish":{"type":"boolean","description":"End immediately on final click. Return Done or the verified expected text."},
                    "window_id":{"type":"string"},
                    "window_title":{"type":"string"},
                    "target":{"type":"string","description":"Unique label, word or number from the requested control"},
                    "role":{"type":"string"},
                    "expect_text":{"type":"string","description":"Check visible window text after dispatch"},
                    "current_position":{"type":"boolean","description":"Click at the pointer without a label or coordinates"},
                    "modifiers":{"type":"string","description":"Example ctrl+shift"},
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "double": { "type": "boolean" },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot"] }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let result = if ["target", "window_id", "window_title", "expect_text"]
                .iter()
                .any(|k| args.get(k).is_some())
            {
                target::click(args, ctx).await
            } else {
                input::run(self.id(), args, ctx).await
            };
            result.unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

pub struct DesktopScrollTool;
impl Tool for DesktopScrollTool {
    fn id(&self) -> &'static str {
        "desktop_scroll"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Scroll the mouse wheel (positive up, negative down).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the latest desktop image"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "coord_space":{"type":"string","enum":["screen","screenshot"]},
                    "amount": { "type": "integer" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" }
                },
                "required": ["amount"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            input::run(self.id(), args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

pub struct DesktopTypeTextTool;
impl Tool for DesktopTypeTextTool {
    fn id(&self) -> &'static str {
        "desktop_type_text"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Type text into an external focused Windows app (steals OS keyboard; use `browser_type` for built-in browser).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the latest desktop image"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"}, "text": { "type": "string" } },
                "required": ["text"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            input::run(self.id(), args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

pub struct DesktopPressKeysTool;
impl Tool for DesktopPressKeysTool {
    fn id(&self) -> &'static str {
        "desktop_press_keys"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "Press key combinations like 'ctrl+s', 'alt+tab', or comma-separated chords.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the latest desktop image"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "hold_ms":{"type":"integer","minimum":0,"maximum":2000}, "keys": { "type": "string" } },
                "required": ["keys"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            input::run(self.id(), args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

fn vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                ..Default::default()
            },
        },
    }
}

fn parse_combo(combo: &str) -> Option<(Vec<VIRTUAL_KEY>, VIRTUAL_KEY)> {
    let parts: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let name = *parts.last()?;
    let mut mods = Vec::new();
    let key = if let Some(key) = resolve_vk(name) {
        key
    } else {
        let sym = match name {
            "plus" => "+",
            "minus" => "-",
            "comma" => ",",
            other => other,
        };
        if sym.encode_utf16().count() != 1 {
            return None;
        }
        let encoded = unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::VkKeyScanW(sym.encode_utf16().next()?)
        };
        if encoded == -1 {
            return None;
        }
        for (bit, modifier) in [(1, VK_SHIFT), (2, VK_CONTROL), (4, VK_MENU)] {
            if (encoded >> 8) & bit != 0 {
                mods.push(modifier);
            }
        }
        VIRTUAL_KEY(encoded as u16 & 255)
    };
    for &p in &parts[..parts.len() - 1] {
        let m = match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => VK_CONTROL,
            "shift" => VK_SHIFT,
            "alt" => VK_MENU,
            "win" | "windows" | "super" | "meta" => VK_LWIN,
            _ => return None,
        };
        if !mods.contains(&m) {
            mods.push(m);
        }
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
        s if s.len() > 1 && s.starts_with('f') => {
            let n: u16 = s[1..].parse().ok()?;
            (1..=12)
                .contains(&n)
                .then_some(VIRTUAL_KEY(VK_F1.0 + n - 1))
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
    fn id(&self) -> &'static str {
        "desktop_screenshot"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Capture window_id or window_title, otherwise monitor. For window images use frame_id and coord_space=screenshot for clicks and crops.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id":{"type":"string"}, "coord_space":{"type":"string","enum":["screen","screenshot"]},
                    "window_id":{"type":"string"},"window_title":{"type":"string"},
                    "monitor_x":{"type":"integer"}, "monitor_y":{"type":"integer"},
                    "wait_for_change_ms":{"type":"integer","minimum":0,"maximum":2500,"description":"Wait locally for visible change since the last full image."},
                    "wait_ms":{"type":"integer","minimum":0,"maximum":10000},
                    "x": { "type": "number", "description": "Physical display X coordinate" },
                    "y": { "type": "number", "description": "Physical display Y coordinate" },
                    "width": { "type": "number", "description": "Closeup box width in screen pixels (default 420)" },
                    "height": { "type": "number", "description": "Closeup box height in screen pixels (default 280)" },
                    "zoom": { "type": "number", "description": "Upscale ratio 1.0..4.0 for native-DPI closeup (default 2.0)" },
                    "grid_overlay": { "type": "boolean", "description": "Draw screen-coordinate reference ticks (default false)" },
                    "image_path": { "type": "string", "description": "Previously captured display file to enlarge locally" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let out_dir = ctx.data_dir.join("screenshots");
            let x = args.get("x").and_then(|v| v.as_f64());
            let y = args.get("y").and_then(|v| v.as_f64());
            let width = args
                .get("width")
                .and_then(|v| v.as_f64())
                .filter(|&v| v > 0.0);
            let height = args
                .get("height")
                .and_then(|v| v.as_f64())
                .filter(|&v| v > 0.0);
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
                    .unwrap_or(false);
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

            let mut r = capture::shot(&args, ctx).await;
            let wait = args["wait_for_change_ms"].as_u64().unwrap_or(0).min(2500);
            let start = std::time::Instant::now();
            let mut poll = args.clone();
            poll["wait_ms"] = json!(0);
            poll["fresh"] = json!(true);
            while x.is_none()
                && wait > 0
                && start.elapsed().as_millis() < u128::from(wait)
                && r.as_ref().is_ok_and(|v| v["visual_change"] == false)
                && gestu_llm::control::TURN.try_with(|_| ()).is_ok()
            {
                tokio::time::sleep(std::time::Duration::from_millis(65)).await;
                r = capture::shot(&poll, ctx).await;
            }
            r.unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

pub struct DesktopDragTool;
impl Tool for DesktopDragTool {
    fn id(&self) -> &'static str {
        "desktop_drag"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Drag the mouse from (from_x, from_y) to (to_x, to_y) smoothly (for selecting text, resizing, or drag-and-drop).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the latest desktop image"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "modifiers":{"type":"string","description":"Example ctrl+shift"},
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
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            input::run(self.id(), args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

pub struct DesktopUiTreeTool;
impl Tool for DesktopUiTreeTool {
    fn id(&self) -> &'static str {
        "desktop_ui_tree"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read Windows controls. Reuse window_id. Pass since=snapshot_id for changes. Apply zero-based [index,control] replacements then truncate to length.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id":{"type":"string"},"since":{"type":"string"},
                    "window_title": { "type": "string", "description": "Unique title substring (default foreground)" },
                    "max_depth": { "type": "integer", "description": "Max depth (default 5, max 8)" },
                    "max_elements": { "type": "integer", "description": "Max controls (default 100, max 250)" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        _ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let result = async {
                let win = target::select(&args, _ctx)?;
                target::read(&win, &args, true).await
            }
            .await;
            result.unwrap_or_else(|e: String| json!({"success":false,"error":e}))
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
        found: Vec<(HWND, bool)>,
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
                    state
                        .found
                        .push((hwnd, title.to_ascii_lowercase() == state.needle_lower));
                }
            }
            BOOL(1)
        }
    }
    let mut search = Search {
        needle_lower: needle.to_ascii_lowercase(),
        found: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM((&mut search as *mut Search) as isize),
        );
    }
    if search.found.len() == 1 {
        return Some(search.found[0].0);
    }
    let mut exact = search.found.into_iter().filter(|(_, exact)| *exact);
    let h = exact.next()?.0;
    exact.next().is_none().then_some(h)
}

fn walk_uia_node(
    walker: &IUIAutomationTreeWalker,
    el: &IUIAutomationElement,
    depth: usize,
    max_depth: usize,
    max_elements: usize,
    out: &mut Vec<Value>,
    incomplete: &mut bool,
) {
    if out.len() >= max_elements {
        return;
    }
    unsafe {
        let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
        let auto_id = el
            .CurrentAutomationId()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let ct = el.CurrentControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
        let ct_name = control_type_name(ct);
        let enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
        let rect = el.CurrentBoundingRectangle().unwrap_or_default();
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let value = if el.CurrentIsPassword().map_or(true, |p| p.as_bool()) {
            None
        } else {
            el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .ok()
                .and_then(|p| p.CurrentValue().ok())
                .map(|b| b.to_string())
                .filter(|s| !s.is_empty())
        };

        let interesting = !name.trim().is_empty()
            || !auto_id.trim().is_empty()
            || value.is_some()
            || matches!(
                ct_name,
                "Button" | "Edit" | "MenuItem" | "TabItem" | "ComboBox" | "CheckBox" | "Hyperlink"
            );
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
        if depth >= max_depth && walker.GetFirstChildElement(el).is_ok() {
            *incomplete = true;
        }
        if depth >= max_depth || out.len() >= max_elements {
            return;
        }
        if let Ok(mut child) = walker.GetFirstChildElement(el) {
            loop {
                walk_uia_node(
                    walker,
                    &child,
                    depth + 1,
                    max_depth,
                    max_elements,
                    out,
                    incomplete,
                );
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

fn inspect_ui_tree(hwnd: HWND, max_depth: usize, max_elements: usize) -> Value {
    unsafe {
        if hwnd.0.is_null() {
            return json!({ "success": false, "error": "No target window handle available." });
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..len as usize]);

        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let did_init = hr.is_ok();
        let mut incomplete = false;
        let result = (|| -> Result<Vec<Value>, String> {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("UI Automation COM init failed: {e}"))?;
            let root = automation
                .ElementFromHandle(hwnd)
                .map_err(|e| format!("ElementFromHandle failed: {e}"))?;
            let walker = automation
                .ControlViewWalker()
                .map_err(|e| format!("ControlViewWalker failed: {e}"))?;
            let mut controls = Vec::new();
            walk_uia_node(
                &walker,
                &root,
                0,
                max_depth,
                max_elements,
                &mut controls,
                &mut incomplete,
            );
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
                "truncated": incomplete || controls.len() >= max_elements,
                "controls": controls,
            }),
            Err(e) => json!({ "success": false, "error": e }),
        }
    }
}

#[cfg(test)]
#[path = "control_bench.rs"]
mod control_bench;

pub fn desktop_control_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DesktopActiveWindowTool),
        Arc::new(DesktopUiTreeTool),
        Arc::new(native::NativeAction),
        Arc::new(DesktopMoveMouseTool),
        Arc::new(DesktopClickTool),
        Arc::new(DesktopDragTool),
        Arc::new(DesktopScrollTool),
        Arc::new(DesktopTypeTextTool),
        Arc::new(DesktopPressKeysTool),
        Arc::new(DesktopScreenshotTool),
    ]
}
