use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    CUIAutomation, ExpandCollapseState, ExpandCollapseState_Collapsed,
    ExpandCollapseState_Expanded, ExpandCollapseState_LeafNode,
    ExpandCollapseState_PartiallyExpanded, IUIAutomation, IUIAutomationCacheRequest,
    IUIAutomationElement, ToggleState, ToggleState_Indeterminate, ToggleState_Off, ToggleState_On,
    TreeScope_Descendants, TreeScope_Element, UIA_AppBarControlTypeId, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_CalendarControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataGridControlTypeId,
    UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_GroupControlTypeId,
    UIA_HasKeyboardFocusPropertyId, UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_IsEnabledPropertyId,
    UIA_IsExpandCollapsePatternAvailablePropertyId, UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_IsScrollItemPatternAvailablePropertyId, UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
    UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId,
    UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_SeparatorControlTypeId, UIA_SliderControlTypeId,
    UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TableControlTypeId, UIA_TextControlTypeId,
    UIA_ThumbControlTypeId, UIA_TitleBarControlTypeId, UIA_ToggleToggleStatePropertyId,
    UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValueValuePropertyId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VIRTUAL_KEY, VK_ADD, VK_APPS, VK_BACK, VK_BROWSER_BACK, VK_BROWSER_FAVORITES,
    VK_BROWSER_FORWARD, VK_BROWSER_HOME, VK_BROWSER_REFRESH, VK_BROWSER_SEARCH, VK_BROWSER_STOP,
    VK_CAPITAL, VK_CONTROL, VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1,
    VK_HOME, VK_INSERT, VK_LEFT, VK_LWIN, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_MENU, VK_MULTIPLY, VK_NEXT, VK_NUMLOCK, VK_NUMPAD0,
    VK_PAUSE, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RWIN, VK_SCROLL, VK_SHIFT,
    VK_SNAPSHOT, VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE,
    VK_VOLUME_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, SM_CXSCREEN, SM_CYSCREEN,
    SetCursorPos,
};
use windows::core::{BOOL, BSTR};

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
            description: "Report window_id, title, process_name, pid, elevated, minimized, maximized, and screen coordinates of the foreground window.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move { read_active_window_for(ctx) })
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
        let title = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process_name = target::process_name_for_pid(pid).unwrap_or_default();
        let elevated = target::is_pid_elevated(pid);
        let minimized = IsIconic(hwnd).as_bool();
        let maximized = IsZoomed(hwnd).as_bool();
        let mut rect = RECT::default();
        let has_rect = GetWindowRect(hwnd, &mut rect).is_ok();
        let mut out = json!({
            "success": true,
            "title": title,
            "process_name": process_name,
            "pid": pid,
            "elevated": elevated,
            "minimized": minimized,
            "maximized": maximized,
        });
        if has_rect {
            out["left"] = json!(rect.left);
            out["top"] = json!(rect.top);
            out["width"] = json!(rect.right - rect.left);
            out["height"] = json!(rect.bottom - rect.top);
        }
        out
    }
}

fn read_active_window_for(ctx: &ToolContext) -> Value {
    let mut out = read_active_window();
    if out["success"] == true {
        let hwnd = unsafe { GetForegroundWindow() };
        if !hwnd.0.is_null()
            && let Ok(win) = target::register_hwnd(hwnd, ctx)
        {
            out["window_id"] = json!(win.id);
        }
    }
    out
}

pub struct DesktopListWindowsTool;
impl Tool for DesktopListWindowsTool {
    fn id(&self) -> &'static str {
        "desktop_list_windows"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List top-level Windows apps (visible, minimized, maximized, cloaked, and optionally hidden system-tray apps) with window_id, process_name, pid, elevated status, covered status, bounds, and monitor layout. Every returned window_id works immediately in desktop_window, desktop_ui_tree, desktop_ui_action, desktop_screenshot, and desktop_click.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Optional case-insensitive substring filter on title or process_name"},
                    "include_minimized": {"type": "boolean", "description": "Include minimized and cloaked windows (default true)"},
                    "include_hidden_tray": {"type": "boolean", "description": "Also surface hidden top-level windows of non-system tray apps (state='hidden_tray') AND a tray_icons array discovered via UIA on the taskbar notification area, overflow chevron, and open overflow popup with click_x/click_y (default false)"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Max windows to return (default 40)"}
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
            target::list_windows(&args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success": false, "error": e}))
        })
    }
}

pub struct DesktopWindowTool;
impl Tool for DesktopWindowTool {
    fn id(&self) -> &'static str {
        "desktop_window"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Focus, restore, minimize, maximize, move/resize, snap, or close any Windows window (including minimized, covered, off-screen, or hidden_tray windows) by window_id, window_title, or process_name.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type": "string"},
                    "window_title": {"type": "string"},
                    "process_name": {"type": "string"},
                    "action": {
                        "type": "string",
                        "enum": ["focus", "restore", "minimize", "maximize", "move_resize", "snap", "close"]
                    },
                    "x": {"type": "integer", "description": "Target X for action='move_resize'"},
                    "y": {"type": "integer", "description": "Target Y for action='move_resize'"},
                    "width": {"type": "integer", "minimum": 1, "description": "Target width for action='move_resize'"},
                    "height": {"type": "integer", "minimum": 1, "description": "Target height for action='move_resize'"},
                    "snap": {
                        "type": "string",
                        "enum": ["left", "right", "top_left", "top_right", "bottom_left", "bottom_right", "center"],
                        "description": "Snap layout on target monitor work area for action='snap'"
                    },
                    "monitor_index": {"type": "integer", "minimum": 0, "description": "Optional monitor index from desktop_list_windows for action='snap'"},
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
            target::manage_window(args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success": false, "error": e}))
        })
    }
}

pub struct DesktopLaunchAppTool;
impl Tool for DesktopLaunchAppTool {
    fn id(&self) -> &'static str {
        "desktop_launch_app"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Launch or reveal a Windows application cleanly in milliseconds by friendly name (e.g. 'MSI Afterburner', 'Task Manager', 'Notepad', 'Calculator'), executable path, or built-in Windows URI (ms-settings:, calculator:, ms-photos:, ms-windows-store:, ms-clock:, ms-screenclip:, ms-paint:). Checks running/minimized/tray windows first when focus_if_running=true and returns the window_id.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "app": {"type": "string", "description": "Friendly app name, local executable path, or built-in Windows URI (ms-settings:, calculator:, ms-photos:, ms-windows-store:, ms-clock:, ms-screenclip:, ms-paint:)"},
                    "args": {"type": "string", "description": "Optional launch arguments (plain flags/paths; shell metacharacters blocked)"},
                    "focus_if_running": {"type": "boolean", "description": "Restore/focus an already-running or tray-hidden window first (default true)"},
                    "wait_ms": {"type": "integer", "minimum": 0, "maximum": 8000, "description": "Wait up to wait_ms for the window to appear (default 2500, max 8000)"},
                    "intent_id": {"type": "string"}
                },
                "required": ["app"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            target::launch_app(args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success": false, "error": e}))
        })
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
            description: "Move the mouse pointer to screen (x, y). Pass coord_space='screenshot' with frame_id to use coordinates directly from desktop_screenshot.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the desktop image"},
                    "window_id": {"type":"string"},
                    "window_title": {"type":"string"},
                    "process_name": {"type":"string"},
                    "reveal": {"type":"boolean","description":"Restore/focus the target window before moving (default true when a window selector is passed)"},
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
            description: "Click a Windows control or coordinates once. Pass target + window_id/window_title/process_name for local UIA click, or x/y with coord_space='screenshot' + frame_id. When a window selector is provided, reveal defaults to true so covered or minimized windows are restored cleanly before clicking.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the desktop image (for coord_space='screenshot')"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "track":{"type":"boolean","description":"For a moving pixel target click its center from one screenshot. Reacquire locally just before input."},
                    "report_expected":{"type":"boolean","description":"With finish and expect_text, return the exact verified text as final answer."},
                    "finish":{"type":"boolean","description":"End immediately on final click. Return Done or the verified expected text."},
                    "window_id":{"type":"string"},
                    "window_title":{"type":"string"},
                    "process_name":{"type":"string"},
                    "reveal":{"type":"boolean","description":"Restore and bring covered/minimized target window forward after approval (default true when window_id/window_title/process_name is passed)"},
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
            let result = if [
                "target",
                "window_id",
                "window_title",
                "process_name",
                "expect_text",
            ]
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
            description: "Scroll the mouse wheel vertically or horizontally. Pass amount (positive up, negative down) or combine amount with direction ('up', 'down', 'left', 'right'). Optionally pass window_id/window_title/process_name (with reveal=true default) to scroll inside a specific window.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from the desktop image (only needed with coord_space='screenshot')"},
                    "window_id": {"type":"string"},
                    "window_title": {"type":"string"},
                    "process_name": {"type":"string"},
                    "reveal": {"type":"boolean","description":"Restore/focus the target window before scrolling (default true when a window selector is passed)"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "coord_space":{"type":"string","enum":["screen","screenshot"]},
                    "amount": { "type": "integer" },
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"], "description": "Optional scroll direction ('up'/'down' vertical wheel, 'left'/'right' horizontal wheel)" },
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
            description: "Type text into an external focused Windows app (optionally pass window_id/window_title/process_name to focus it first; use `browser_type` for built-in browser).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type":"string","description":"Optional target window to focus before typing"},
                    "window_title": {"type":"string","description":"Optional target window title to focus before typing"},
                    "process_name": {"type":"string","description":"Optional target process name to focus before typing"},
                    "reveal": {"type":"boolean","description":"Restore/focus target window when a window selector is given (default true)"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "text": { "type": "string" }
                },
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
            description: "Press key combinations like 'ctrl+s', 'alt+tab', 'ctrl+tab', or comma-separated chords. Optionally pass window_id/window_title/process_name to focus that window first.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type":"string","description":"Optional target window to focus before sending keys"},
                    "window_title": {"type":"string","description":"Optional target window title to focus before sending keys"},
                    "process_name": {"type":"string","description":"Optional target process name to focus before sending keys"},
                    "reveal": {"type":"boolean","description":"Restore/focus target window when a window selector is given (default true)"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "hold_ms":{"type":"integer","minimum":0,"maximum":2000},
                    "keys": { "type": "string" }
                },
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

pub(crate) fn is_extended_vk(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_LWIN
            | VK_RWIN
            | VK_APPS
            | VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_SNAPSHOT
            | VK_DIVIDE
            | VK_RCONTROL
            | VK_RMENU
            | VK_NUMLOCK
            | VK_BROWSER_BACK
            | VK_BROWSER_FORWARD
            | VK_BROWSER_REFRESH
            | VK_BROWSER_STOP
            | VK_BROWSER_SEARCH
            | VK_BROWSER_FAVORITES
            | VK_BROWSER_HOME
            | VK_VOLUME_MUTE
            | VK_VOLUME_DOWN
            | VK_VOLUME_UP
            | VK_MEDIA_NEXT_TRACK
            | VK_MEDIA_PREV_TRACK
            | VK_MEDIA_STOP
            | VK_MEDIA_PLAY_PAUSE
    )
}

fn vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended_vk(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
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
        "delete" | "del" => Some(VK_DELETE),
        "insert" | "ins" => Some(VK_INSERT),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "pageup" | "pgup" => Some(VK_PRIOR),
        "pagedown" | "pgdn" => Some(VK_NEXT),
        "up" => Some(VK_UP),
        "down" => Some(VK_DOWN),
        "left" => Some(VK_LEFT),
        "right" => Some(VK_RIGHT),
        "printscreen" | "prtsc" => Some(VK_SNAPSHOT),
        "pause" => Some(VK_PAUSE),
        "win" | "windows" | "lwin" => Some(VK_LWIN),
        "rwin" => Some(VK_RWIN),
        "apps" | "contextmenu" => Some(VK_APPS),
        "capslock" | "caps_lock" => Some(VK_CAPITAL),
        "numlock" | "num_lock" => Some(VK_NUMLOCK),
        "scrolllock" | "scroll_lock" => Some(VK_SCROLL),
        "numpad_add" | "num_add" => Some(VK_ADD),
        "numpad_subtract" | "num_subtract" => Some(VK_SUBTRACT),
        "numpad_multiply" | "num_multiply" => Some(VK_MULTIPLY),
        "numpad_divide" | "num_divide" => Some(VK_DIVIDE),
        "numpad_decimal" | "num_decimal" => Some(VK_DECIMAL),
        "volume_up" => Some(VK_VOLUME_UP),
        "volume_down" => Some(VK_VOLUME_DOWN),
        "volume_mute" => Some(VK_VOLUME_MUTE),
        "media_play_pause" => Some(VK_MEDIA_PLAY_PAUSE),
        "media_next" => Some(VK_MEDIA_NEXT_TRACK),
        "media_prev" | "media_previous" => Some(VK_MEDIA_PREV_TRACK),
        "media_stop" => Some(VK_MEDIA_STOP),
        s if s.starts_with("num") && s.len() == 4 => {
            let d = s.as_bytes()[3];
            d.is_ascii_digit()
                .then_some(VIRTUAL_KEY(VK_NUMPAD0.0 + u16::from(d - b'0')))
        }
        s if s.starts_with("numpad") && s.len() == 7 => {
            let d = s.as_bytes()[6];
            d.is_ascii_digit()
                .then_some(VIRTUAL_KEY(VK_NUMPAD0.0 + u16::from(d - b'0')))
        }
        s if s.len() > 1 && s.starts_with('f') => {
            let n: u16 = s[1..].parse().ok()?;
            (1..=24)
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

/// Runs heavy disk/decode/Lanczos3/grid/JPEG image zoom work on Tokio's blocking pool while
/// reading `gestu-frame:` bytes and publishing the zoomed image on the async task (where
/// `gestu_llm::control::TURN` task-local lives).
#[allow(clippy::too_many_arguments)]
async fn zoom_image_async(
    src_path: PathBuf,
    out_dir: PathBuf,
    x: f64,
    y: f64,
    width: Option<f64>,
    height: Option<f64>,
    zoom: f64,
    grid_overlay: bool,
) -> Result<Value, String> {
    let frame_bytes = if let Some(id) = src_path.to_str().filter(|p| p.starts_with("gestu-frame:"))
    {
        let data = gestu_llm::control::TURN
            .try_with(|s| s.saved_image(id))
            .ok()
            .flatten()
            .ok_or("Frame expired or outside this turn")?;
        Some(data)
    } else {
        None
    };

    let src_display = src_path.display().to_string();
    let (bytes, meta) = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, Value), String> {
        let dyn_img = if let Some(data) = frame_bytes {
            image::load_from_memory(&data)
        } else {
            if !src_path.is_file() {
                return Err(format!("Image file not found: {}", src_path.display()));
            }
            image::open(&src_path)
        }
        .map_err(|e| format!("Failed opening image '{}': {e}", src_path.display()))?;

        let src_w = dyn_img.width().max(1);
        let src_h = dyn_img.height().max(1);
        let centered = width.is_none() && height.is_none();
        let req_w = width
            .unwrap_or((src_w as f64 * 0.35).clamp(120.0, 400.0))
            .max(24.0);
        let req_h = height
            .unwrap_or((src_h as f64 * 0.35).clamp(90.0, 300.0))
            .max(24.0);
        let raw_x = if centered { x - req_w * 0.5 } else { x };
        let raw_y = if centered { y - req_h * 0.5 } else { y };
        let cx = raw_x.clamp(0.0, (src_w.saturating_sub(1)) as f64).round() as u32;
        let cy = raw_y.clamp(0.0, (src_h.saturating_sub(1)) as f64).round() as u32;
        let cw = (req_w.round() as u32)
            .max(16)
            .min(src_w.saturating_sub(cx).max(1));
        let ch = (req_h.round() as u32)
            .max(16)
            .min(src_h.saturating_sub(cy).max(1));

        const ZOOM_MAX_DIM: u32 = 1920;
        let cropped = dyn_img.crop_imm(cx, cy, cw, ch);
        let scale = zoom.clamp(1.0, 4.0);
        let mut target_w = ((cw as f64) * scale).round() as u32;
        let mut target_h = ((ch as f64) * scale).round() as u32;
        if target_w > ZOOM_MAX_DIM || target_h > ZOOM_MAX_DIM {
            let ratio = (ZOOM_MAX_DIM as f64 / (target_w.max(target_h) as f64)).min(1.0);
            target_w = ((target_w as f64) * ratio).round().max(1.0) as u32;
            target_h = ((target_h as f64) * ratio).round().max(1.0) as u32;
        }
        let resized = if target_w != cw || target_h != ch {
            cropped.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3)
        } else {
            cropped
        };
        let mut rgb = resized.to_rgb8();
        if grid_overlay {
            crate::browser::draw_coordinate_grid(
                &mut rgb, cx as f64, cy as f64, cw as f64, ch as f64,
            );
        }
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&rgb)
            .map_err(|e| e.to_string())?;
        let meta = json!({
            "success": true,
            "zoomed": true,
            "source_path": src_display,
            "width": rgb.width(),
            "height": rgb.height(),
            "source_width": src_w,
            "source_height": src_h,
            "clip_x": cx,
            "clip_y": cy,
            "clip_width": cw,
            "clip_height": ch,
            "zoom_scale": scale,
            "grid_overlay": grid_overlay,
        });
        Ok((bytes, meta))
    })
    .await
    .map_err(|e| e.to_string())??;

    let out_path = crate::control::put_image(&out_dir, "zoom", bytes)?;
    let mut out = meta;
    out["path"] = json!(out_path);
    out["_inline_image_path"] = json!(out_path);
    Ok(out)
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
            description: "Capture window_id, window_title, or process_name, otherwise monitor. For window images use frame_id and coord_space=screenshot for clicks and crops.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id":{"type":"string"}, "coord_space":{"type":"string","enum":["screen","screenshot"]},
                    "window_id":{"type":"string"},"window_title":{"type":"string"},"process_name":{"type":"string"},
                    "monitor_x":{"type":"integer"}, "monitor_y":{"type":"integer"},
                    "wait_for_change_ms":{"type":"integer","minimum":0,"maximum":2500,"description":"Wait locally for visible change before encoding."},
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
                return match zoom_image_async(
                    src,
                    out_dir,
                    x.unwrap_or(0.0),
                    y.unwrap_or(0.0),
                    width,
                    height,
                    zoom,
                    grid,
                )
                .await
                {
                    Ok(v) => v,
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let shot_args = if args.get("process_name").is_some() {
                match target::select(&args, ctx) {
                    Ok(win) => {
                        let mut resolved = args.clone();
                        if let Some(obj) = resolved.as_object_mut() {
                            obj.remove("process_name");
                            obj.insert("window_id".into(), json!(win.id));
                        }
                        resolved
                    }
                    Err(e) => return json!({"success": false, "error": e}),
                }
            } else {
                args
            };

            // `wait_for_change_ms` is handled natively inside `capture::shot` using raw-pixel
            // diffing while reusing the active capture session (avoiding cold WGC re-setup loops).
            capture::shot(&shot_args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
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
                    "frame_id": {"type":"string","description":"ID from the desktop image"},
                    "window_id": {"type":"string"},
                    "window_title": {"type":"string"},
                    "process_name": {"type":"string"},
                    "reveal": {"type":"boolean","description":"Restore/focus the target window before dragging (default true when a window selector is passed)"},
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
            description: "Read Windows UI Automation controls in level-order (BFS) so navigation panes, tabs, toolbars, and primary buttons appear before deep table rows. Compact by default (interactive_only=true). Use query, control_types, or root_automation_id to narrow large apps; reuse window_id and pass since=snapshot_id for deltas.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type": "string"},
                    "window_title": {"type": "string", "description": "Unique title substring (default foreground)"},
                    "process_name": {"type": "string", "description": "Process name selector (e.g. Taskmgr.exe)"},
                    "since": {"type": "string", "description": "Previous snapshot_id for compact delta output"},
                    "query": {"type": "string", "description": "Optional case-insensitive substring filter on name, automation_id, or value"},
                    "control_types": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Optional UIA control type filter (e.g. ['Button', 'TabItem', 'ListItem'])"
                    },
                    "interactive_only": {"type": "boolean", "description": "Keep interactive controls, tabs, and meaningful labels while skipping decorative Pane/Group/Custom noise (default true)"},
                    "include_offscreen": {"type": "boolean", "description": "Include scrolled/collapsed offscreen items with offscreen:true (default true)"},
                    "root_automation_id": {"type": "string", "description": "Optional automation_id to scope traversal to a subtree"},
                    "max_depth": {"type": "integer", "description": "Max BFS depth (default 8, max 20)"},
                    "max_elements": {"type": "integer", "description": "Max controls returned (default 100, max 300)"}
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
            let result = async {
                let win = target::select_any(&args, ctx)?;
                target::read(&win, &args, true).await
            }
            .await;
            result.unwrap_or_else(|e: String| json!({"success":false,"error":e}))
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct UiTreeOptions {
    pub max_depth: usize,
    pub max_elements: usize,
    pub query: Option<String>,
    pub control_types: Vec<String>,
    pub interactive_only: bool,
    pub include_offscreen: bool,
    pub root_automation_id: Option<String>,
}

impl UiTreeOptions {
    pub fn from_args(a: &Value) -> Self {
        let query = a["query"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let control_types = a["control_types"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let root_automation_id = a["root_automation_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Self {
            max_depth: a["max_depth"].as_u64().unwrap_or(8).clamp(1, 20) as usize,
            max_elements: a["max_elements"].as_u64().unwrap_or(100).clamp(10, 300) as usize,
            query,
            control_types,
            interactive_only: a["interactive_only"].as_bool().unwrap_or(true),
            include_offscreen: a["include_offscreen"].as_bool().unwrap_or(true),
            root_automation_id,
        }
    }

    pub fn filter_signature(&self) -> String {
        format!(
            "q={:?}|ct={:?}|io={}|off={}|root={:?}",
            self.query,
            self.control_types,
            self.interactive_only,
            self.include_offscreen,
            self.root_automation_id
        )
    }
}

pub(crate) fn control_type_name(ct: UIA_CONTROLTYPE_ID) -> &'static str {
    match ct {
        x if x == UIA_ButtonControlTypeId => "Button",
        x if x == UIA_CalendarControlTypeId => "Calendar",
        x if x == UIA_CheckBoxControlTypeId => "CheckBox",
        x if x == UIA_ComboBoxControlTypeId => "ComboBox",
        x if x == UIA_EditControlTypeId => "Edit",
        x if x == UIA_HyperlinkControlTypeId => "Hyperlink",
        x if x == UIA_ImageControlTypeId => "Image",
        x if x == UIA_ListItemControlTypeId => "ListItem",
        x if x == UIA_ListControlTypeId => "List",
        x if x == UIA_MenuControlTypeId => "Menu",
        x if x == UIA_MenuBarControlTypeId => "MenuBar",
        x if x == UIA_MenuItemControlTypeId => "MenuItem",
        x if x == UIA_ProgressBarControlTypeId => "ProgressBar",
        x if x == UIA_RadioButtonControlTypeId => "RadioButton",
        x if x == UIA_ScrollBarControlTypeId => "ScrollBar",
        x if x == UIA_SliderControlTypeId => "Slider",
        x if x == UIA_SpinnerControlTypeId => "Spinner",
        x if x == UIA_StatusBarControlTypeId => "StatusBar",
        x if x == UIA_TabControlTypeId => "Tab",
        x if x == UIA_TabItemControlTypeId => "TabItem",
        x if x == UIA_TextControlTypeId => "Text",
        x if x == UIA_ToolBarControlTypeId => "ToolBar",
        x if x == UIA_ToolTipControlTypeId => "ToolTip",
        x if x == UIA_TreeControlTypeId => "Tree",
        x if x == UIA_TreeItemControlTypeId => "TreeItem",
        x if x == UIA_CustomControlTypeId => "Custom",
        x if x == UIA_GroupControlTypeId => "Group",
        x if x == UIA_ThumbControlTypeId => "Thumb",
        x if x == UIA_DataGridControlTypeId => "DataGrid",
        x if x == UIA_DataItemControlTypeId => "DataItem",
        x if x == UIA_DocumentControlTypeId => "Document",
        x if x == UIA_SplitButtonControlTypeId => "SplitButton",
        x if x == UIA_WindowControlTypeId => "Window",
        x if x == UIA_PaneControlTypeId => "Pane",
        x if x == UIA_HeaderControlTypeId => "Header",
        x if x == UIA_HeaderItemControlTypeId => "HeaderItem",
        x if x == UIA_TableControlTypeId => "Table",
        x if x == UIA_TitleBarControlTypeId => "TitleBar",
        x if x == UIA_SeparatorControlTypeId => "Separator",
        x if x == UIA_AppBarControlTypeId => "AppBar",
        _ => "Control",
    }
}

pub(crate) fn toggle_state_name(st: ToggleState) -> &'static str {
    if st == ToggleState_On {
        "on"
    } else if st == ToggleState_Indeterminate {
        "indeterminate"
    } else if st == ToggleState_Off {
        "off"
    } else {
        "unknown"
    }
}

pub(crate) fn expand_state_name(st: ExpandCollapseState) -> &'static str {
    if st == ExpandCollapseState_Expanded {
        "expanded"
    } else if st == ExpandCollapseState_PartiallyExpanded {
        "partially_expanded"
    } else if st == ExpandCollapseState_Collapsed {
        "collapsed"
    } else if st == ExpandCollapseState_LeafNode {
        "leaf"
    } else {
        "unknown"
    }
}

pub(crate) fn is_interactive_control_type(ct_name: &str) -> bool {
    matches!(
        ct_name,
        "Button"
            | "Edit"
            | "ComboBox"
            | "ListItem"
            | "TabItem"
            | "Tab"
            | "TreeItem"
            | "MenuItem"
            | "Menu"
            | "MenuBar"
            | "CheckBox"
            | "RadioButton"
            | "Hyperlink"
            | "Slider"
            | "SplitButton"
            | "ToolBar"
            | "HeaderItem"
            | "Spinner"
            | "Calendar"
            | "DataItem"
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn should_keep_control(
    opts: &UiTreeOptions,
    ct_name: &str,
    name: &str,
    auto_id: &str,
    value: Option<&str>,
    parent_name: &str,
    has_interactive_pattern: bool,
    is_offscreen: bool,
    w: i32,
    h: i32,
) -> bool {
    let has_bounds = w > 0 && h > 0;
    let has_label = !name.trim().is_empty() || !auto_id.trim().is_empty() || value.is_some();

    if !opts.include_offscreen && (is_offscreen || !has_bounds) {
        return false;
    }
    if !has_bounds && !has_label {
        return false;
    }

    if !opts.control_types.is_empty()
        && !opts
            .control_types
            .iter()
            .any(|t| t.eq_ignore_ascii_case(ct_name))
    {
        return false;
    }

    if let Some(q) = opts.query.as_deref() {
        let name_hit = name.to_ascii_lowercase().contains(q);
        let id_hit = auto_id.to_ascii_lowercase().contains(q);
        let val_hit = value.is_some_and(|v| v.to_ascii_lowercase().contains(q));
        if !name_hit && !id_hit && !val_hit {
            return false;
        }
        return true;
    }

    if opts.interactive_only {
        if is_interactive_control_type(ct_name) || has_interactive_pattern {
            // Skip completely empty interactive containers with no bounds/label.
            return has_label || has_bounds;
        }
        // Keep meaningful non-duplicate named Text labels (needed for status/headings/deltas)
        // while dropping duplicate child Text inside Buttons/ListItems and all decorative
        // Pane/Group/Custom/Image/ScrollBar/Separator/Window wrappers.
        if ct_name == "Text" {
            let trimmed = name.trim();
            return !trimmed.is_empty() && trimmed != parent_name.trim();
        }
        return false;
    }

    has_label || is_interactive_control_type(ct_name) || has_interactive_pattern
}

pub(crate) fn build_uia_cache_request(
    automation: &IUIAutomation,
) -> Result<IUIAutomationCacheRequest, String> {
    unsafe {
        let req = automation
            .CreateCacheRequest()
            .map_err(|e| format!("CreateCacheRequest failed: {e}"))?;
        let props = [
            UIA_NamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsInvokePatternAvailablePropertyId,
            UIA_IsSelectionItemPatternAvailablePropertyId,
            UIA_IsTogglePatternAvailablePropertyId,
            UIA_IsExpandCollapsePatternAvailablePropertyId,
            UIA_IsValuePatternAvailablePropertyId,
            UIA_IsScrollItemPatternAvailablePropertyId,
            UIA_ValueValuePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
        ];
        for prop in props {
            let _ = req.AddProperty(prop);
        }
        let _ = req.SetTreeScope(TreeScope_Element);
        Ok(req)
    }
}

unsafe fn cached_bool_prop(
    el: &IUIAutomationElement,
    prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<bool> {
    let v = unsafe { el.GetCachedPropertyValue(prop) }.ok()?;
    bool::try_from(&v).ok()
}

unsafe fn cached_i32_prop(
    el: &IUIAutomationElement,
    prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<i32> {
    let v = unsafe { el.GetCachedPropertyValue(prop) }.ok()?;
    i32::try_from(&v).ok()
}

unsafe fn cached_string_prop(
    el: &IUIAutomationElement,
    prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<String> {
    let v = unsafe { el.GetCachedPropertyValue(prop) }.ok()?;
    BSTR::try_from(&v)
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty())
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

fn inspect_ui_tree(hwnd: HWND, opts: &UiTreeOptions, cancel: &AtomicBool) -> Value {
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

        let result = (|| -> Result<Vec<Value>, String> {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("UI Automation COM init failed: {e}"))?;
            let cache_req = build_uia_cache_request(&automation)?;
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
            let mut queue: VecDeque<(IUIAutomationElement, usize, String)> = VecDeque::new();
            queue.push_back((root, 0, String::new()));

            while let Some((el, depth, parent_name)) = queue.pop_front() {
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

                let name = el.CachedName().map(|b| b.to_string()).unwrap_or_default();
                let auto_id = el
                    .CachedAutomationId()
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                let ct = el.CachedControlType().unwrap_or(UIA_CONTROLTYPE_ID(0));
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
                    cached_bool_prop(&el, UIA_IsInvokePatternAvailablePropertyId).unwrap_or(false);
                let has_select =
                    cached_bool_prop(&el, UIA_IsSelectionItemPatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_toggle =
                    cached_bool_prop(&el, UIA_IsTogglePatternAvailablePropertyId).unwrap_or(false);
                let has_expand =
                    cached_bool_prop(&el, UIA_IsExpandCollapsePatternAvailablePropertyId)
                        .unwrap_or(false);
                let has_value =
                    cached_bool_prop(&el, UIA_IsValuePatternAvailablePropertyId).unwrap_or(false);
                let has_scroll = cached_bool_prop(&el, UIA_IsScrollItemPatternAvailablePropertyId)
                    .unwrap_or(false);

                let has_interactive_pattern =
                    has_invoke || has_select || has_toggle || has_expand || has_value;

                let value = if is_password || !has_value {
                    None
                } else {
                    cached_string_prop(&el, UIA_ValueValuePropertyId)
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
                    let mut item = json!({
                        "depth": depth,
                        "type": ct_name,
                        "name": name.chars().take(120).collect::<String>(),
                        "enabled": enabled,
                    });
                    if w > 0 && h > 0 {
                        item["click_x"] = json!(rect.left + w / 2);
                        item["click_y"] = json!(rect.top + h / 2);
                        item["rect"] = json!([rect.left, rect.top, w, h]);
                    }
                    if !auto_id.is_empty() {
                        item["automation_id"] = json!(auto_id);
                    }
                    if let Some(v) = value {
                        item["value"] = json!(v.chars().take(160).collect::<String>());
                    }

                    let mut patterns: Vec<&'static str> = Vec::new();
                    if has_invoke {
                        patterns.push("invoke");
                    }
                    if has_select {
                        patterns.push("select");
                    }
                    if has_toggle {
                        patterns.push("toggle");
                    }
                    if has_expand {
                        patterns.push("expand");
                    }
                    if has_value {
                        patterns.push("value");
                    }
                    if has_scroll {
                        patterns.push("scroll");
                    }
                    if !patterns.is_empty() {
                        item["patterns"] = json!(patterns);
                    }

                    if is_offscreen {
                        item["offscreen"] = json!(true);
                    }
                    if has_focus {
                        item["focused"] = json!(true);
                    }
                    if has_select
                        && cached_bool_prop(&el, UIA_SelectionItemIsSelectedPropertyId)
                            == Some(true)
                    {
                        item["selected"] = json!(true);
                    }
                    if has_toggle
                        && let Some(raw_t) = cached_i32_prop(&el, UIA_ToggleToggleStatePropertyId)
                    {
                        let st = ToggleState(raw_t);
                        if st == ToggleState_On {
                            item["toggled"] = json!(true);
                        } else if st == ToggleState_Indeterminate {
                            item["toggled"] = json!("indeterminate");
                        }
                    }
                    if has_expand
                        && let Some(raw_e) =
                            cached_i32_prop(&el, UIA_ExpandCollapseExpandCollapseStatePropertyId)
                    {
                        let st = ExpandCollapseState(raw_e);
                        if st == ExpandCollapseState_Expanded
                            || st == ExpandCollapseState_PartiallyExpanded
                        {
                            item["expanded"] = json!(true);
                        } else if st == ExpandCollapseState_Collapsed {
                            item["expanded"] = json!(false);
                        }
                    }

                    controls.push(item);
                    if controls.len() >= opts.max_elements {
                        incomplete = true;
                        break;
                    }
                }

                if depth >= opts.max_depth {
                    if !incomplete && walker.GetFirstChildElement(&el).is_ok() {
                        incomplete = true;
                    }
                    continue;
                }

                if let Ok(mut child) = walker.GetFirstChildElementBuildCache(&el, &cache_req) {
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            return Err("UI Automation walk cancelled".into());
                        }
                        queue.push_back((child.clone(), depth + 1, name.clone()));
                        match walker.GetNextSiblingElementBuildCache(&child, &cache_req) {
                            Ok(next) => child = next,
                            Err(_) => break,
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
            Ok(controls) => json!({
                "success": true,
                "window_title": title,
                "screen_width": GetSystemMetrics(SM_CXSCREEN),
                "screen_height": GetSystemMetrics(SM_CYSCREEN),
                "control_count": controls.len(),
                "visited_count": visited_count,
                "truncated": incomplete || controls.len() >= opts.max_elements,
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
        Arc::new(DesktopListWindowsTool),
        Arc::new(DesktopWindowTool),
        Arc::new(DesktopLaunchAppTool),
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

#[cfg(test)]
mod desktop_tests {
    use super::*;

    #[test]
    fn desktop_control_registers_all_three_new_os_tools_with_expected_effects_and_schemas() {
        let tools = desktop_control_tools();
        let by_id = |id: &str| tools.iter().find(|t| t.id() == id).cloned();

        let list = by_id("desktop_list_windows").expect("desktop_list_windows registered");
        assert_eq!(list.effect(), ToolEffect::ReadOnly);
        let list_props = &list.schema().parameters["properties"];
        assert!(list_props["query"].is_object());
        assert!(list_props["include_minimized"].is_object());
        assert!(list_props["include_hidden_tray"].is_object());
        assert!(list_props["limit"].is_object());

        let win = by_id("desktop_window").expect("desktop_window registered");
        assert_eq!(win.effect(), ToolEffect::World);
        let win_props = &win.schema().parameters["properties"];
        assert!(win_props["window_id"].is_object());
        assert!(win_props["window_title"].is_object());
        assert!(win_props["process_name"].is_object());
        assert!(win_props["action"].is_object());
        assert!(win_props["snap"].is_object());

        let launch = by_id("desktop_launch_app").expect("desktop_launch_app registered");
        assert_eq!(launch.effect(), ToolEffect::World);
        let launch_props = &launch.schema().parameters["properties"];
        assert!(launch_props["app"].is_object());
        assert!(launch_props["args"].is_object());
        assert!(launch_props["focus_if_running"].is_object());
        assert!(launch_props["wait_ms"].is_object());

        // Keyboard tool schemas must not advertise the misleading frame_id trap.
        let type_props = &by_id("desktop_type_text").unwrap().schema().parameters["properties"];
        assert!(type_props.get("frame_id").is_none());
        assert!(type_props["window_id"].is_object());
        assert!(type_props["reveal"].is_object());

        let key_props = &by_id("desktop_press_keys").unwrap().schema().parameters["properties"];
        assert!(key_props.get("frame_id").is_none());
        assert!(key_props["window_id"].is_object());
        assert!(key_props["reveal"].is_object());

        // Native UI action schema includes all expanded actions.
        let ui_action_enum = by_id("desktop_ui_action").unwrap().schema().parameters["properties"]
            ["action"]["enum"]
            .as_array()
            .unwrap()
            .clone();
        for expected in [
            "invoke",
            "focus",
            "select",
            "toggle",
            "set_value",
            "get_value",
            "expand",
            "collapse",
            "scroll_into_view",
        ] {
            assert!(
                ui_action_enum.iter().any(|v| v == expected),
                "missing desktop_ui_action '{expected}'"
            );
        }
    }

    #[test]
    fn bfs_uia_filtering_keeps_nav_and_interactive_controls_and_skips_decorative_noise() {
        let default_opts = UiTreeOptions::from_args(&json!({}));
        assert!(default_opts.interactive_only);
        assert!(default_opts.include_offscreen);

        // Keeps interactive Button, TabItem, ListItem, even offscreen with label.
        assert!(should_keep_control(
            &default_opts,
            "Button",
            "Performance",
            "NavPerformance",
            None,
            "Navigation",
            true,
            false,
            120,
            32,
        ));
        assert!(should_keep_control(
            &default_opts,
            "ListItem",
            "Services",
            "NavServices",
            None,
            "Navigation",
            true,
            true,
            0,
            0,
        ));
        // Drops decorative Pane/Group/Custom/Image noise when no interactive pattern.
        for noisy in [
            "Pane",
            "Group",
            "Custom",
            "Image",
            "ScrollBar",
            "Separator",
            "Window",
        ] {
            assert!(
                !should_keep_control(
                    &default_opts,
                    noisy,
                    "Container",
                    "Pane1",
                    None,
                    "",
                    false,
                    false,
                    400,
                    300,
                ),
                "expected '{noisy}' wrapper to be filtered out in interactive_only mode"
            );
        }
        // Drops duplicate child Text matching its parent Button label, keeps distinct status Text.
        assert!(!should_keep_control(
            &default_opts,
            "Text",
            "Send",
            "",
            None,
            "Send",
            false,
            false,
            40,
            18,
        ));
        assert!(should_keep_control(
            &default_opts,
            "Text",
            "Count 1",
            "",
            None,
            "Form1",
            false,
            false,
            60,
            18,
        ));

        // Query + control_types + include_offscreen=false filtering.
        let filtered_opts = UiTreeOptions::from_args(&json!({
            "query": "perf",
            "control_types": ["ListItem", "TabItem"],
            "include_offscreen": false,
        }));
        assert!(should_keep_control(
            &filtered_opts,
            "ListItem",
            "Performance",
            "",
            None,
            "",
            true,
            false,
            100,
            30,
        ));
        assert!(!should_keep_control(
            &filtered_opts,
            "ListItem",
            "Performance",
            "",
            None,
            "",
            true,
            true,
            100,
            30,
        ));
        assert!(!should_keep_control(
            &filtered_opts,
            "Button",
            "Performance",
            "",
            None,
            "",
            true,
            false,
            100,
            30,
        ));
    }

    #[test]
    fn control_type_name_covers_standard_win32_and_winui3_types() {
        assert_eq!(control_type_name(UIA_TabControlTypeId), "Tab");
        assert_eq!(control_type_name(UIA_SliderControlTypeId), "Slider");
        assert_eq!(
            control_type_name(UIA_SplitButtonControlTypeId),
            "SplitButton"
        );
        assert_eq!(control_type_name(UIA_ToolBarControlTypeId), "ToolBar");
        assert_eq!(control_type_name(UIA_HeaderItemControlTypeId), "HeaderItem");
        assert_eq!(control_type_name(UIA_MenuControlTypeId), "Menu");
        assert_eq!(control_type_name(UIA_GroupControlTypeId), "Group");
        assert_eq!(control_type_name(UIA_CustomControlTypeId), "Custom");
        assert_eq!(control_type_name(UIA_DataGridControlTypeId), "DataGrid");
    }

    #[tokio::test]
    async fn desktop_window_and_launch_app_validate_bad_inputs_before_side_effects() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        let bad_win = DesktopWindowTool
            .execute(json!({"action": "teleport", "window_id": "missing"}), &ctx)
            .await;
        assert_eq!(bad_win["success"], false);
        assert!(
            bad_win["error"]
                .as_str()
                .unwrap_or("")
                .contains("Unknown desktop_window action")
        );

        let bad_launch = DesktopLaunchAppTool
            .execute(json!({"app": "notepad.exe & whoami"}), &ctx)
            .await;
        assert_eq!(bad_launch["success"], false);
        assert!(
            bad_launch["error"]
                .as_str()
                .unwrap_or("")
                .contains("metacharacters")
        );

        let list = DesktopListWindowsTool
            .execute(json!({"limit": 10, "include_minimized": true}), &ctx)
            .await;
        assert_eq!(list["success"], true, "{list}");
        assert!(list["windows"].is_array());
        assert!(list["monitors"].is_array());
        assert!(list["gestu_elevated"].is_boolean());
        assert!(list.get("tray_icons").is_none());

        let list_tray = DesktopListWindowsTool
            .execute(
                json!({"limit": 10, "include_minimized": true, "include_hidden_tray": true}),
                &ctx,
            )
            .await;
        assert_eq!(list_tray["success"], true, "{list_tray}");
        assert!(list_tray["tray_icons"].is_array(), "{list_tray}");

        let bad_snap = DesktopWindowTool
            .execute(
                json!({"action": "snap", "snap": "invalid_pos", "window_id": "missing"}),
                &ctx,
            )
            .await;
        assert_eq!(bad_snap["success"], false);

        let bad_action = native::NativeAction
            .execute(json!({"action": "teleport"}), &ctx)
            .await;
        assert_eq!(bad_action["success"], false);
        assert!(
            bad_action["error"]
                .as_str()
                .unwrap_or("")
                .contains("Unknown action")
        );

        let active = DesktopActiveWindowTool.execute(json!({}), &ctx).await;
        if active["success"] == true {
            assert!(active["pid"].is_u64());
            assert!(active["elevated"].is_boolean());
            assert!(active["minimized"].is_boolean());
            assert!(active["maximized"].is_boolean());
            assert!(active["process_name"].is_string());
        }
    }

    #[test]
    fn extended_vk_flags_and_expanded_vk_names_are_accurate() {
        for ext in [
            VK_LWIN,
            VK_RWIN,
            VK_APPS,
            VK_INSERT,
            VK_DELETE,
            VK_HOME,
            VK_END,
            VK_PRIOR,
            VK_NEXT,
            VK_LEFT,
            VK_RIGHT,
            VK_UP,
            VK_DOWN,
            VK_SNAPSHOT,
            VK_DIVIDE,
            VK_RCONTROL,
            VK_RMENU,
            VK_NUMLOCK,
            VK_BROWSER_BACK,
            VK_BROWSER_HOME,
            VK_VOLUME_MUTE,
            VK_VOLUME_DOWN,
            VK_VOLUME_UP,
            VK_MEDIA_NEXT_TRACK,
            VK_MEDIA_PREV_TRACK,
            VK_MEDIA_STOP,
            VK_MEDIA_PLAY_PAUSE,
        ] {
            assert!(is_extended_vk(ext), "expected {ext:?} to be extended");
            unsafe {
                let down = vk_input(ext, false);
                let up = vk_input(ext, true);
                assert_eq!(down.Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY);
                assert_eq!(
                    up.Anonymous.ki.dwFlags,
                    KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP
                );
            }
        }
        for regular in [
            VK_RETURN, VK_TAB, VK_ESCAPE, VK_SPACE, VK_F1, VK_CAPITAL, VK_SCROLL,
        ] {
            assert!(
                !is_extended_vk(regular),
                "expected {regular:?} not extended"
            );
            unsafe {
                assert_eq!(
                    vk_input(regular, false).Anonymous.ki.dwFlags,
                    KEYBD_EVENT_FLAGS(0)
                );
                assert_eq!(
                    vk_input(regular, true).Anonymous.ki.dwFlags,
                    KEYEVENTF_KEYUP
                );
            }
        }
        assert_eq!(resolve_vk("f13"), Some(VIRTUAL_KEY(VK_F1.0 + 12)));
        assert_eq!(resolve_vk("f24"), Some(VIRTUAL_KEY(VK_F1.0 + 23)));
        assert_eq!(resolve_vk("f25"), None);
        assert_eq!(resolve_vk("apps"), Some(VK_APPS));
        assert_eq!(resolve_vk("contextmenu"), Some(VK_APPS));
        assert_eq!(resolve_vk("capslock"), Some(VK_CAPITAL));
        assert_eq!(resolve_vk("numlock"), Some(VK_NUMLOCK));
        assert_eq!(resolve_vk("scrolllock"), Some(VK_SCROLL));
        assert_eq!(resolve_vk("num0"), Some(VK_NUMPAD0));
        assert_eq!(resolve_vk("num9"), Some(VIRTUAL_KEY(VK_NUMPAD0.0 + 9)));
        assert_eq!(resolve_vk("numpad_add"), Some(VK_ADD));
        assert_eq!(resolve_vk("numpad_subtract"), Some(VK_SUBTRACT));
        assert_eq!(resolve_vk("numpad_multiply"), Some(VK_MULTIPLY));
        assert_eq!(resolve_vk("numpad_divide"), Some(VK_DIVIDE));
        assert_eq!(resolve_vk("numpad_decimal"), Some(VK_DECIMAL));
        assert_eq!(resolve_vk("volume_up"), Some(VK_VOLUME_UP));
        assert_eq!(resolve_vk("volume_down"), Some(VK_VOLUME_DOWN));
        assert_eq!(resolve_vk("volume_mute"), Some(VK_VOLUME_MUTE));
        assert_eq!(resolve_vk("media_play_pause"), Some(VK_MEDIA_PLAY_PAUSE));
        assert_eq!(resolve_vk("media_next"), Some(VK_MEDIA_NEXT_TRACK));
        assert_eq!(resolve_vk("media_prev"), Some(VK_MEDIA_PREV_TRACK));
        assert_eq!(resolve_vk("media_stop"), Some(VK_MEDIA_STOP));
    }

    #[test]
    fn updated_schemas_expose_window_selectors_scroll_direction_and_deeper_uia_caps() {
        let tools = desktop_control_tools();
        let by_id = |id: &str| tools.iter().find(|t| t.id() == id).cloned().unwrap();

        for tool_id in ["desktop_move_mouse", "desktop_drag"] {
            let props = &by_id(tool_id).schema().parameters["properties"];
            for key in ["window_id", "window_title", "process_name", "reveal"] {
                assert!(
                    props[key].is_object(),
                    "{tool_id} missing schema property '{key}'"
                );
            }
        }

        let shot_props = &by_id("desktop_screenshot").schema().parameters["properties"];
        assert!(shot_props["process_name"].is_object());

        let scroll_props = &by_id("desktop_scroll").schema().parameters["properties"];
        assert_eq!(
            scroll_props["direction"]["enum"],
            json!(["up", "down", "left", "right"])
        );

        let launch_props = &by_id("desktop_launch_app").schema().parameters["properties"];
        assert_eq!(launch_props["wait_ms"]["maximum"], json!(8000));

        let defaults = UiTreeOptions::from_args(&json!({}));
        assert_eq!(defaults.max_depth, 8);
        assert_eq!(defaults.max_elements, 100);
        let maxed = UiTreeOptions::from_args(&json!({"max_depth": 99, "max_elements": 999}));
        assert_eq!(maxed.max_depth, 20);
        assert_eq!(maxed.max_elements, 300);
    }
}
