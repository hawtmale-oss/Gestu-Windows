use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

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

pub(crate) const MAX_TYPED_CHARS: usize = 4000;
#[path = "capture.rs"]
pub(crate) mod capture;
#[path = "graphics_capture.rs"]
mod graphics;
#[path = "desktop_input.rs"]
pub(crate) mod input;
#[path = "native_action.rs"]
pub(crate) mod native;
#[path = "window_target.rs"]
pub(crate) mod target;

static CONTROL_ACTIVE_DEPTH: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Re-entrant RAII guard arming `activity::set_control_active(true)` while desktop automation
/// executes so the 60fps Agent Cursor and `WH_MOUSE_LL`/`WH_KEYBOARD_LL` user-takeover hook stay
/// active across nested macro steps and always disarm cleanly on exit or panic.
pub(crate) struct ControlActiveGuard;

impl ControlActiveGuard {
    pub(crate) fn arm() -> Self {
        if CONTROL_ACTIVE_DEPTH.fetch_add(1, Ordering::AcqRel) == 0 {
            crate::activity::set_control_active(true);
        }
        Self
    }
}

impl Drop for ControlActiveGuard {
    fn drop(&mut self) {
        if CONTROL_ACTIVE_DEPTH.fetch_sub(1, Ordering::AcqRel) == 1 {
            crate::activity::set_control_active(false);
        }
    }
}

pub(crate) fn desktop_error_json(e: String) -> Value {
    if e.starts_with("USER_ACTIVE:") {
        json!({ "success": false, "code": "USER_ACTIVE", "error": e })
    } else {
        json!({ "success": false, "error": e })
    }
}

/// Formats the compact `[Desktop State]` turn footer injected into the trailing user turn
/// (never mutating the system prompt, preserving KV prefix cache). When `external_activity_notice`
/// is `Some(non_empty)`, appends it as a concise line alerting the model to re-observe.
pub fn format_desktop_state_note(
    fg_title: &str,
    fg_process: &str,
    gestu_elevated: bool,
    external_activity_notice: Option<&str>,
) -> String {
    let title = fg_title.trim();
    let proc_name = fg_process.trim();
    let fg_desc = match (title.is_empty(), proc_name.is_empty()) {
        (false, false) => format!("\"{title}\" ({proc_name})"),
        (false, true) => format!("\"{title}\""),
        (true, false) => proc_name.to_string(),
        (true, true) => "(none)".to_string(),
    };
    let base = format!(
        "[Desktop State]\nForeground window: {fg_desc} | gestu_elevated: {gestu_elevated}"
    );
    if let Some(notice) = external_activity_notice
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!("{base}\n{notice}")
    } else {
        base
    }
}

/// Builds the live `[Desktop State]` turn footer and drains any pending one-shot
/// external-activity notice from [`crate::input_watch::drain_external_activity_notices`].
pub fn format_desktop_state_footer(
    fg_title: &str,
    fg_process: &str,
    gestu_elevated: bool,
) -> String {
    let notice = crate::input_watch::drain_external_activity_notices();
    format_desktop_state_note(fg_title, fg_process, gestu_elevated, notice.as_deref())
}

pub(crate) async fn confirm_desktop(ctx: &ToolContext, action_desc: &str, detail: &str) -> bool {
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

pub struct DesktopObserveTool;
impl Tool for DesktopObserveTool {
    fn id(&self) -> &'static str {
        "desktop_observe"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Primary desktop perception tool: captures the target window (window_id, window_title, or process_name) or monitor, overlays crisp numbered Set-of-Mark corner pills ([1], [2], ...) on interactive UIA elements onto an annotated JPEG while keeping raw Frame pixels clean for zoom/diffing, and returns frame_id, marks_legend, visual_diff_pct, and settled_ms.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type": "string", "description": "Target window_id from desktop_list_windows"},
                    "window_title": {"type": "string", "description": "Unique visible window title substring"},
                    "process_name": {"type": "string", "description": "Target process name (e.g. Taskmgr.exe)"},
                    "annotate": {"type": "boolean", "description": "Overlay numbered Set-of-Mark badges on interactive UIA elements (default true)"},
                    "query": {"type": "string", "description": "Optional case-insensitive filter (supports | or , OR-terms) on element name/automation_id/type"},
                    "max_marks": {"type": "integer", "minimum": 1, "maximum": 80, "description": "Max numbered marks to render (default 45, cap 80)"},
                    "settle": {"type": "boolean", "description": "Wait adaptively for UI surface animation to settle before annotating (default false)"},
                    "settle_ms": {"type": "integer", "minimum": 0, "maximum": 3000, "description": "Max adaptive settle window in ms when settle=true (default 500, cap 3000)"},
                    "include_offscreen": {"type": "boolean", "description": "Include offscreen UIA elements if intersecting frame (default false; use desktop_ui_tree for offscreen inspection)"},
                    "monitor_x": {"type": "integer", "description": "Optional screen X selecting which monitor to observe"},
                    "monitor_y": {"type": "integer", "description": "Optional screen Y selecting which monitor to observe"}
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
            crate::som::observe(args, ctx, None)
                .await
                .unwrap_or_else(|e| json!({"success": false, "error": e}))
        })
    }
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

pub(crate) fn read_active_window() -> Value {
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

pub(crate) fn read_active_window_for(ctx: &ToolContext) -> Value {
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
                    "query": {"type": "string", "description": "Optional case-insensitive filter on title or process_name; supports | or , OR-terms (e.g. 'afterburner|task manager|riva')"},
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

pub struct DesktopListAppsTool;
impl Tool for DesktopListAppsTool {
    fn id(&self) -> &'static str {
        "desktop_list_apps"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List installed Windows Start Menu and Store/UWP/MSIX applications (name, AUMID, exe_path, is_running) natively via Windows Shell COM without PowerShell. Pass the returned name or AUMID directly to desktop_launch_app.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive substring filter over app name, AUMID, or executable path (omit or empty to list installed apps)"
                    },
                    "max_matches": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200,
                        "description": "Maximum number of apps to return (default 25, clamped 1..=200)"
                    },
                    "force_refresh": {
                        "type": "boolean",
                        "description": "Bypass the 60s StartApps cache and rescan Windows AppsFolder (default false)"
                    }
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
            let query = args["query"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let max_matches = args["max_matches"]
                .as_u64()
                .unwrap_or(25)
                .clamp(1, 200) as usize;
            let force_refresh = args["force_refresh"].as_bool().unwrap_or(false);
            let res = tokio::task::spawn_blocking(move || {
                target::discover_start_apps(query.as_deref(), max_matches, force_refresh)
            })
            .await;
            match res {
                Ok(Ok(apps)) => json!({
                    "success": true,
                    "count": apps.len(),
                    "apps": apps,
                }),
                Ok(Err(e)) => json!({ "success": false, "error": e }),
                Err(e) => json!({ "success": false, "error": e.to_string() }),
            }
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
            description: "Focus, restore, show in background without stealing focus (show_background), minimize, maximize, move/resize, snap, or close any Windows window (including minimized, covered, off-screen, or hidden_tray windows) by window_id, window_title, or process_name.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type": "string"},
                    "window_title": {"type": "string"},
                    "process_name": {"type": "string"},
                    "action": {
                        "type": "string",
                        "enum": ["focus", "restore", "show_background", "minimize", "maximize", "move_resize", "snap", "close"],
                        "description": "Window action; 'show_background' restores a minimized window in the background via SW_SHOWNOACTIVATE without stealing focus"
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
                .unwrap_or_else(desktop_error_json)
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
            description: "Launch or reveal a Windows application cleanly in milliseconds by friendly name (e.g. 'MSI Afterburner', 'Task Manager', 'Notepad', 'Calculator'), installed StartApp display name or AUMID (from desktop_list_apps), local executable path, or built-in Windows URI (ms-settings:, calculator:, ms-photos:, ms-windows-store:, ms-clock:, ms-screenclip:, ms-paint:). Checks running/minimized/tray windows first when focus_if_running=true and returns the window_id.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "app": {"type": "string", "description": "Friendly app name, StartApps name or AUMID (from desktop_list_apps), local executable path, or built-in Windows URI (ms-settings:, calculator:, ms-photos:, ms-windows-store:, ms-clock:, ms-screenclip:, ms-paint:)"},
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
                .unwrap_or_else(desktop_error_json)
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
            description: "Move the mouse pointer to a Set-of-Mark ID (mark) or (x, y). Pass coord_space='screenshot' or 'normalized' (0..1000) with frame_id from desktop_observe / desktop_screenshot, or set background=true for Level 4 PostMessage hover/move without stealing focus or moving the physical cursor.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from desktop_observe or desktop_screenshot"},
                    "mark": {"type":"integer","minimum":1,"description":"Set-of-Mark ID from desktop_observe"},
                    "window_id": {"type":"string"},
                    "window_title": {"type":"string"},
                    "process_name": {"type":"string"},
                    "reveal": {"type":"boolean","description":"Restore/focus the target window before moving (default true when a window selector is passed)"},
                    "background": {"type":"boolean","description":"Level 4 background PostMessage pointer move (WM_MOUSEMOVE) without stealing focus or moving the physical mouse cursor (default false)"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot", "normalized"] }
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
            input::run(self.id(), args, ctx)
                .await
                .unwrap_or_else(desktop_error_json)
        })
    }
}

pub(crate) async fn execute_mark_click(
    a: Value,
    ctx: &ToolContext,
    require_confirm: bool,
    claim_action: bool,
    fast_glide: bool,
    frame_override: Option<crate::control::Frame>,
) -> Result<Value, String> {
    if a.get("target").is_some()
        || a.get("x").is_some()
        || a.get("y").is_some()
        || a["current_position"] == true
    {
        return Err("Specify mark separately from target or x/y coordinates.".into());
    }
    let mark_id = a["mark"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n >= 1)
        .ok_or("Invalid mark id (expected integer >= 1).")?;

    let button = a["button"].as_str().unwrap_or("left");
    if !matches!(button, "left" | "right" | "middle") {
        return Err("Unknown mouse button".into());
    }
    if let Some(m) = a["modifiers"].as_str()
        && !m.trim().is_empty()
        && parse_combo(&format!("{m}+a")).is_none()
    {
        return Err("Unknown modifier".into());
    }

    let frame = match frame_override {
        Some(f) => f,
        None => crate::control::Frame::latest("desktop", &capture::stamp())?,
    };
    let mark = frame
        .resolve_mark(mark_id)
        .ok_or_else(|| {
            format!(
                "Unknown mark [{mark_id}] on current frame ({} marks available). Run desktop_observe to refresh marks.",
                frame.marks_len()
            )
        })?
        .clone();

    let is_bg = a["background"] == true;
    let explicit_window = a.get("window_id").is_some()
        || a.get("window_title").is_some()
        || a.get("process_name").is_some();
    let reveal = a["reveal"].as_bool().unwrap_or(explicit_window && !is_bg);
    let bound = if explicit_window {
        Some(if is_bg || reveal {
            target::select_any(&a, ctx)?
        } else {
            target::select(&a, ctx)?
        })
    } else if let Some((w, _)) = &frame.window {
        Some(w.clone())
    } else if mark.hwnd != 0 {
        target::register_hwnd(HWND(mark.hwnd as *mut _), ctx).ok()
    } else {
        None
    };

    // Elevated windows are transparently routed through the persistent Elevated Desktop Broker
    // by `native::execute_mark_uia` and `input::run_bound_with_options`.

    let expect_text = if a.get("expect_text").is_some() {
        Some(
            a["expect_text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid expected text")?
                .to_owned(),
        )
    } else {
        None
    };

    let prefer_uia = a["prefer_uia"].as_bool().unwrap_or(true);
    let double = a["double"] == true;
    let clicks = a
        .get("clicks")
        .and_then(Value::as_u64)
        .map(|c| c.clamp(1, 3) as u32)
        .unwrap_or(if double { 2 } else { 1 });
    let click_hold_ms = input::clamp_click_hold_ms(a["hold_ms"].as_u64().unwrap_or(0));
    let has_mods = a["modifiers"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    let tracked = a["track"] == true;
    let uia_action = if prefer_uia
        && !is_bg
        && button == "left"
        && clicks == 1
        && click_hold_ms == 0
        && !has_mods
        && !tracked
        && ctx.settings.is_tool_enabled("desktop_ui_tree", true)
    {
        crate::som::preferred_uia_action(&mark.control_type, &mark.patterns)
    } else {
        None
    };

    let mut already_confirmed = !require_confirm;
    let mut already_claimed = !claim_action;

    if let Some(action) = uia_action {
        if !already_confirmed {
            let detail = format!(
                "mark [{}] {} '{}' via zero-hijack UIA {action} in {}",
                mark.id,
                mark.control_type,
                mark.name,
                bound
                    .as_ref()
                    .map(|w| format!("'{}' ({})", target::window_title(w.handle()), w.id))
                    .unwrap_or_else(|| read_active_window()["title"].to_string())
            );
            if !confirm_desktop(ctx, &format!("desktop_click [{}]", mark.id), &detail).await {
                return Err("Desktop action declined".into());
            }
            already_confirmed = true;
        }
        if !already_claimed {
            crate::control::claim(
                "desktop",
                Some(&frame),
                &format!("mark_click:{}:{action}", mark.id),
            )?;
            already_claimed = true;
        } else {
            crate::control::check()?;
        }

        match native::execute_mark_uia(
            &mark,
            action,
            &frame,
            bound.as_ref(),
            expect_text.as_deref(),
            ctx,
        )
        .await
        {
            Ok(mut out) => {
                if a["observe"] == true {
                    if !ctx.settings.is_tool_enabled("desktop_screenshot", true) {
                        out["observation_error"] = json!("Desktop screenshots disabled");
                    } else {
                        let mut view = json!({ "fresh": true });
                        if let Some(w) = &bound {
                            view["window_id"] = json!(w.id);
                        }
                        match capture::shot(&view, ctx).await {
                            Ok(v) => {
                                if let Some(obj) = v.as_object() {
                                    out.as_object_mut().unwrap().extend(obj.clone());
                                }
                            }
                            Err(e) => out["observation_error"] = json!(e),
                        }
                    }
                }
                return Ok(out);
            }
            Err(uia_err) => {
                let lower = uia_err.to_ascii_lowercase();
                if crate::control::check().is_err()
                    || lower.contains("interrupted")
                    || lower.contains("uipi")
                    || lower.contains("administrator")
                    || lower.contains("uac")
                    || lower.contains("elevated desktop broker")
                {
                    return Err(uia_err);
                }
                // Fall back smoothly to exact `mark.center` physical click without re-prompting.
            }
        }
    }

    let mut phys_args = a.clone();
    if let Some(obj) = phys_args.as_object_mut() {
        obj.remove("mark");
        obj.remove("frame_id");
        obj.remove("prefer_uia");
        obj.insert("x".into(), json!(mark.center[0]));
        obj.insert("y".into(), json!(mark.center[1]));
        obj.insert("coord_space".into(), json!("screen"));
    }

    let opts = input::InputOptions {
        require_confirm: !already_confirmed,
        claim_action: !already_claimed,
        fast_glide,
        mark_hint: Some(mark.clone()),
        frame_override: None,
    };
    let mut out =
        input::run_bound_with_options("desktop_click", phys_args, ctx, bound.as_ref(), opts)
            .await?;
    if let Some(w) = &bound {
        out["window_id"] = json!(w.id);
        if let Some(txt) = expect_text {
            let wait = a["timeout_ms"].as_u64().unwrap_or(1200).min(10000);
            target::verify(&mut out, w, &txt, wait).await;
        }
    }
    Ok(out)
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
            description: "Click a Windows control once by Set-of-Mark ID (mark, auto-promoting standard single left-clicks to zero-hijack UIA when supported), by target label, or by (x, y) with coord_space='normalized' (0..1000), 'screenshot', or 'screen'. Supports click-and-hold (hold_ms 0..=5000) and Level 4 background PostMessage clicks (background=true) without stealing focus or moving the physical mouse cursor. Foreground clicks leave the physical cursor where it finishes.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id": {"type":"string","description":"ID from desktop_observe or desktop_screenshot"},
                    "mark": {"type":"integer","minimum":1,"description":"Set-of-Mark ID from desktop_observe (auto-promotes to zero-hijack UIA when prefer_uia=true)"},
                    "prefer_uia": {"type":"boolean","description":"Auto-promote standard single left-click on a mark to zero-hijack UIA Invoke/Select/Toggle/Expand (default true)"},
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
                    "background":{"type":"boolean","description":"Level 4 background PostMessage click to target window without stealing focus or moving the physical mouse cursor (default false)"},
                    "hold_ms":{"type":"integer","minimum":0,"maximum":5000,"description":"Hold mouse button down for hold_ms milliseconds before releasing (0..=5000)"},
                    "clicks":{"type":"integer","minimum":1,"maximum":3,"description":"Number of clicks (1..=3; overrides double)"},
                    "target":{"type":"string","description":"Unique label, word or number from the requested control"},
                    "role":{"type":"string"},
                    "expect_text":{"type":"string","description":"Check visible window text after dispatch"},
                    "current_position":{"type":"boolean","description":"Click at the pointer without a label or coordinates"},
                    "modifiers":{"type":"string","description":"Example ctrl+shift"},
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "double": { "type": "boolean" },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot", "normalized"] }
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
            let result = if args.get("mark").is_some() {
                execute_mark_click(args, ctx, true, true, false, None).await
            } else if [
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
            result.unwrap_or_else(desktop_error_json)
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
                    "frame_id": {"type":"string","description":"ID from desktop_observe or desktop_screenshot (for mark or coord_space='screenshot'/'normalized')"},
                    "mark": {"type":"integer","minimum":1,"description":"Optional Set-of-Mark ID from desktop_observe to scroll at"},
                    "window_id": {"type":"string"},
                    "window_title": {"type":"string"},
                    "process_name": {"type":"string"},
                    "reveal": {"type":"boolean","description":"Restore/focus the target window before scrolling (default true when a window selector is passed)"},
                    "intent_id": {"type":"string","description":"Reuse for the same intended action"},
                    "expect_title": {"type":"string","description":"Wait for the foreground title to contain this text"},
                    "timeout_ms": {"type":"integer","maximum":10000},
                    "observe": {"type":"boolean","description":"Include the next desktop image after dispatch"},
                    "coord_space":{"type":"string","enum":["screen","screenshot","normalized"]},
                    "amount": { "type": "integer" },
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"], "description": "Optional scroll direction ('up'/'down' vertical wheel, 'left'/'right' horizontal wheel)" },
                    "x": { "type": "number" },
                    "y": { "type": "number" }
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
                .unwrap_or_else(desktop_error_json)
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
            description: "Type text into an external focused Windows app (optionally pass window_id/window_title/process_name to focus it first, or set background=true for Level 4 PostMessage typing without stealing focus; use `browser_type` for built-in browser).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type":"string","description":"Optional target window to focus (or target in background) before typing"},
                    "window_title": {"type":"string","description":"Optional target window title to focus (or target in background) before typing"},
                    "process_name": {"type":"string","description":"Optional target process name to focus (or target in background) before typing"},
                    "reveal": {"type":"boolean","description":"Restore/focus target window when a window selector is given (default true unless background=true)"},
                    "background": {"type":"boolean","description":"Level 4 background PostMessage text typing (WM_CHAR/WM_KEYDOWN) into target window without stealing focus (default false)"},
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
                .unwrap_or_else(desktop_error_json)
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
            description: "Press key combinations like 'ctrl+s', 'alt+tab', 'ctrl+tab', or comma-separated chords. Optionally pass window_id/window_title/process_name to focus that window first, or set background=true for Level 4 PostMessage non-modifier key presses without stealing focus.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type":"string","description":"Optional target window to focus (or target in background) before sending keys"},
                    "window_title": {"type":"string","description":"Optional target window title to focus (or target in background) before sending keys"},
                    "process_name": {"type":"string","description":"Optional target process name to focus (or target in background) before sending keys"},
                    "reveal": {"type":"boolean","description":"Restore/focus target window when a window selector is given (default true unless background=true)"},
                    "background": {"type":"boolean","description":"Level 4 background PostMessage single non-modifier key presses into target window without stealing focus; modifier chords return unsupported_framework guidance (default false)"},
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
                .unwrap_or_else(desktop_error_json)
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

pub(crate) fn parse_combo(combo: &str) -> Option<(Vec<VIRTUAL_KEY>, VIRTUAL_KEY)> {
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
                    "frame_id":{"type":"string"}, "coord_space":{"type":"string","enum":["screen","screenshot","normalized"]},
                    "window_id":{"type":"string"},"window_title":{"type":"string"},"process_name":{"type":"string"},
                    "annotate":{"type":"boolean","description":"Overlay numbered Set-of-Mark badges on interactive UIA elements and return marks_legend (default false)"},
                    "query":{"type":"string","description":"Optional Set-of-Mark element filter when annotate=true"},
                    "max_marks":{"type":"integer","minimum":1,"maximum":80,"description":"Max Set-of-Mark badges when annotate=true (default 45, cap 80)"},
                    "settle":{"type":"boolean","description":"Wait adaptively for UI surface settle before encoding"},
                    "settle_ms":{"type":"integer","minimum":0,"maximum":3000,"description":"Max adaptive settle duration in ms"},
                    "include_offscreen":{"type":"boolean","description":"Include offscreen UIA elements when annotate=true (default false)"},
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

            if args["annotate"] == true {
                return crate::som::observe(args, ctx, None)
                    .await
                    .unwrap_or_else(|e| json!({"success": false, "error": e}));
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
                    "from_x": { "type": "number" },
                    "from_y": { "type": "number" },
                    "to_x": { "type": "number" },
                    "to_y": { "type": "number" },
                    "button": { "type": "string", "enum": ["left", "right"] },
                    "coord_space": { "type": "string", "enum": ["screen", "screenshot", "normalized"] }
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
                .unwrap_or_else(desktop_error_json)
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
            description: "Read Windows UI Automation controls in level-order (BFS) so navigation panes, tabs, toolbars, and primary buttons appear before deep table rows. Compact by default (interactive_only=true). Use query, control_types, or root_automation_id to narrow large apps; pass show_diff=true (or since=snapshot_id) for compact incremental deltas.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "window_id": {"type": "string"},
                    "window_title": {"type": "string", "description": "Unique title substring (default foreground)"},
                    "process_name": {"type": "string", "description": "Process name selector (e.g. Taskmgr.exe)"},
                    "since": {"type": "string", "description": "Previous snapshot_id for compact delta output"},
                    "show_diff": {"type": "boolean", "description": "When true, return only UIA changes since the previous read of this window; falls back to full tree on baseline, option change, or >50 changes"},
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
                let out = target::read(&win, &args, true).await?;
                let title = out["window_title"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| target::window_title(win.handle()));
                crate::input_watch::watch_window(win.hwnd_u64(), title);
                Ok::<Value, String>(out)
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

#[cfg(test)]
#[path = "control_bench.rs"]
mod control_bench;

pub fn desktop_control_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DesktopObserveTool),
        Arc::new(crate::desktop_act::DesktopActTool),
        Arc::new(DesktopActiveWindowTool),
        Arc::new(DesktopListAppsTool),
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

    #[test]
    fn desktop_observe_and_desktop_act_registered_first_with_som_and_normalized_schemas() {
        let tools = desktop_control_tools();
        assert_eq!(tools[0].id(), "desktop_observe");
        assert_eq!(tools[0].effect(), ToolEffect::ReadOnly);
        assert_eq!(tools[1].id(), "desktop_act");
        assert_eq!(tools[1].effect(), ToolEffect::World);

        let by_id = |id: &str| tools.iter().find(|t| t.id() == id).cloned().unwrap();

        let obs_props = &by_id("desktop_observe").schema().parameters["properties"];
        for key in [
            "window_id",
            "window_title",
            "process_name",
            "annotate",
            "query",
            "max_marks",
            "settle",
            "settle_ms",
            "include_offscreen",
        ] {
            assert!(
                obs_props[key].is_object(),
                "desktop_observe missing property '{key}'"
            );
        }

        let act_props = &by_id("desktop_act").schema().parameters["properties"];
        for key in [
            "steps",
            "window_id",
            "window_title",
            "process_name",
            "observe",
            "annotate",
            "settle_ms",
        ] {
            assert!(
                act_props[key].is_object(),
                "desktop_act missing property '{key}'"
            );
        }

        // mark + coord_space="normalized" wired across click, move_mouse, scroll, and ui_action.
        for id in [
            "desktop_click",
            "desktop_move_mouse",
            "desktop_scroll",
            "desktop_ui_action",
        ] {
            let props = &by_id(id).schema().parameters["properties"];
            assert!(props["mark"].is_object(), "{id} missing 'mark' property");
            let cs = props["coord_space"]["enum"].as_array().unwrap();
            assert!(
                cs.iter().any(|v| v == "normalized"),
                "{id} missing 'normalized' in coord_space enum"
            );
        }

        // desktop_click exposes prefer_uia and desktop_screenshot exposes optional annotate.
        assert!(by_id("desktop_click").schema().parameters["properties"]["prefer_uia"].is_object());
        assert!(
            by_id("desktop_screenshot").schema().parameters["properties"]["annotate"].is_object()
        );
    }

    #[test]
    fn control_active_guard_is_reentrant_and_disarms_on_last_drop() {
        let g1 = ControlActiveGuard::arm();
        assert!(crate::activity::takeover_enabled());
        {
            let g2 = ControlActiveGuard::arm();
            assert!(crate::activity::takeover_enabled());
            drop(g2);
            // Outer guard still holds control active!
            assert!(crate::activity::takeover_enabled());
        }
        drop(g1);
        assert!(!crate::activity::takeover_enabled());
    }

    #[test]
    fn wave2_cua_tools_and_schemas_expose_list_apps_show_diff_background_hold_ms_and_uia() {
        let tools = desktop_control_tools();
        let by_id = |id: &str| tools.iter().find(|t| t.id() == id).cloned().unwrap();

        // desktop_list_apps registered as ReadOnly with query/max_matches/force_refresh
        let list_apps = by_id("desktop_list_apps");
        assert_eq!(list_apps.effect(), ToolEffect::ReadOnly);
        let la_props = &list_apps.schema().parameters["properties"];
        assert!(la_props["query"].is_object());
        assert_eq!(la_props["max_matches"]["maximum"], json!(200));
        assert!(la_props["force_refresh"].is_object());

        // desktop_ui_tree exposes show_diff
        let ui_tree_props = &by_id("desktop_ui_tree").schema().parameters["properties"];
        assert_eq!(ui_tree_props["show_diff"]["type"], json!("boolean"));

        // desktop_window exposes show_background
        let win_enum = by_id("desktop_window").schema().parameters["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .clone();
        assert!(win_enum.iter().any(|v| v == "show_background"));

        // desktop_launch_app documents StartApps / AUMID support
        let launch_desc = by_id("desktop_launch_app").schema().description;
        assert!(launch_desc.contains("AUMID") && launch_desc.contains("desktop_list_apps"));

        // desktop_ui_action exposes all expanded actions + width/height/move_x/move_y
        let uia_props = &by_id("desktop_ui_action").schema().parameters["properties"];
        let uia_enum = uia_props["action"]["enum"].as_array().unwrap();
        for act in [
            "invoke",
            "toggle",
            "expand",
            "collapse",
            "set_value",
            "select",
            "focus",
            "scroll_into_view",
            "window_state",
            "resize",
            "move_element",
        ] {
            assert!(
                uia_enum.iter().any(|v| v == act),
                "desktop_ui_action missing '{act}'"
            );
        }
        for geom in ["width", "height", "move_x", "move_y"] {
            assert!(
                uia_props[geom].is_object(),
                "desktop_ui_action missing '{geom}'"
            );
        }

        // desktop_click exposes hold_ms (0..=5000) & background
        let click_props = &by_id("desktop_click").schema().parameters["properties"];
        assert_eq!(click_props["hold_ms"]["maximum"], json!(5000));
        assert_eq!(click_props["background"]["type"], json!("boolean"));

        // desktop_move_mouse, desktop_type_text, desktop_press_keys expose background
        for id in [
            "desktop_move_mouse",
            "desktop_type_text",
            "desktop_press_keys",
        ] {
            let props = &by_id(id).schema().parameters["properties"];
            assert_eq!(
                props["background"]["type"],
                json!("boolean"),
                "{id} missing background boolean property"
            );
        }
    }

    #[test]
    fn desktop_state_footer_includes_drained_external_activity_notice_when_present() {
        let plain = format_desktop_state_note("Notepad", "notepad.exe", false, None);
        assert!(plain.starts_with("[Desktop State]\n"));
        assert!(plain.contains("Notepad"));
        assert!(!plain.contains("External user input"));

        let with_notice = format_desktop_state_note(
            "Notepad",
            "notepad.exe",
            false,
            Some("External user input interacted with watched window(s): \"Notepad\" (hwnd=0x1001). Re-observe before relying on an earlier snapshot."),
        );
        assert!(with_notice.starts_with("[Desktop State]\n"));
        assert!(with_notice.contains("External user input interacted with watched window(s):"));
        assert!(with_notice.contains("Re-observe before relying on an earlier snapshot."));

        // Structured USER_ACTIVE error JSON tags code="USER_ACTIVE".
        let ua = desktop_error_json("USER_ACTIVE: the user is currently typing".into());
        assert_eq!(ua["success"], false);
        assert_eq!(ua["code"], "USER_ACTIVE");
        let regular = desktop_error_json("Some error".into());
        assert_eq!(regular["success"], false);
        assert!(regular.get("code").is_none());
    }

    #[tokio::test]
    async fn background_input_validates_target_and_keys_before_confirmation() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        // background type_text without any window target must return a clean error.
        let res = DesktopTypeTextTool
            .execute(json!({ "text": "hello", "background": true }), &ctx)
            .await;
        assert_eq!(res["success"], false);
        assert!(
            res["error"]
                .as_str()
                .unwrap_or("")
                .contains("Background input requires a target window"),
            "unexpected error: {res}"
        );

        // background press_keys with unknown key must reject upfront.
        let res2 = DesktopPressKeysTool
            .execute(json!({ "keys": "F25", "background": true }), &ctx)
            .await;
        assert_eq!(res2["success"], false);
        assert!(
            res2["error"].as_str().unwrap_or("").contains("Unknown key"),
            "unexpected error: {res2}"
        );
    }
}
