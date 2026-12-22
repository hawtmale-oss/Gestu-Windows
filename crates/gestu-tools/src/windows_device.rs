use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{BOOL, HSTRING, w};

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};
use crate::scoped_fs::ScopedHostFileResolver;

/// A battery-only answer must not include the other device-state fields.
pub struct BatteryStatusTool;

fn battery_snapshot(power: SYSTEM_POWER_STATUS) -> Value {
    let mut result = json!({"success": true});
    if power.ACLineStatus <= 1 {
        result["ac_online"] = json!(power.ACLineStatus == 1);
    }
    // Windows reports 255 for an unknown flag byte and 128 when no battery is installed.
    if power.BatteryFlag != 255 {
        let present = power.BatteryFlag & 128 == 0;
        result["battery_present"] = json!(present);
        if !present {
            return result;
        }
        result["is_charging"] = json!(power.BatteryFlag & 8 != 0);
    }
    if power.BatteryLifePercent <= 100 {
        result["battery_percent"] = json!(power.BatteryLifePercent);
    }
    result
}

impl Tool for BatteryStatusTool {
    fn id(&self) -> &'static str {
        "get_battery_status"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Check PC power, battery presence, charge and percentage when available."
                .into(),
            parameters: json!({"type":"object","properties":{}}),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if !ctx.still_allowed(self) {
                return json!({"success": false, "error": "Power status is disabled."});
            }
            let mut status = SYSTEM_POWER_STATUS::default();
            if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
                return json!({"success": false, "error": "Windows power status is unavailable."});
            }
            battery_snapshot(status)
        })
    }
}

#[test]
fn battery_snapshot_omits_unknown_values_and_other_device_details() {
    let snapshot = |flags, percent| {
        battery_snapshot(SYSTEM_POWER_STATUS {
            ACLineStatus: 1,
            BatteryFlag: flags,
            BatteryLifePercent: percent,
            ..Default::default()
        })
    };
    assert_eq!(snapshot(255, 255), json!({"success":true,"ac_online":true}));
    assert_eq!(
        snapshot(128, 0),
        json!({"success":true,"ac_online":true,"battery_present":false})
    );
    assert_eq!(
        snapshot(8, 77),
        json!({"success":true,"ac_online":true,"battery_present":true,
        "battery_percent":77,"is_charging":true})
    );
}

pub struct DeviceStateTool;
impl Tool for DeviceStateTool {
    fn id(&self) -> &'static str {
        "get_device_state"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect PC battery/power status, RAM usage, CPU count, and uptime."
                .into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        _ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let mut power = SYSTEM_POWER_STATUS::default();
            let power_ok = unsafe { GetSystemPowerStatus(&mut power).is_ok() };

            let mut mem = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            let mem_ok = unsafe { GlobalMemoryStatusEx(&mut mem).is_ok() };

            let cpus = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1);

            let battery_pct = if power_ok && power.BatteryLifePercent != 255 {
                Some(power.BatteryLifePercent)
            } else {
                None
            };
            let ac_online = power_ok && power.ACLineStatus == 1;

            let gb = 1024.0 * 1024.0 * 1024.0;
            json!({
                "success": true,
                "power": {
                    "ac_online": ac_online,
                    "battery_percent": battery_pct,
                },
                "memory": if mem_ok {
                    json!({
                        "total_gb": ((mem.ullTotalPhys as f64 / gb) * 100.0).round() / 100.0,
                        "free_gb": ((mem.ullAvailPhys as f64 / gb) * 100.0).round() / 100.0,
                        "load_percent": mem.dwMemoryLoad,
                    })
                } else {
                    json!(null)
                },
                "system": {
                    "os": "Windows",
                    "processors": cpus,
                }
            })
        })
    }
}

pub struct SetVolumeTool;
impl Tool for SetVolumeTool {
    fn id(&self) -> &'static str {
        "set_volume"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect or set the Windows master audio volume or mute state.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["get", "mute", "unmute", "up", "down"] },
                    "percent": { "type": "integer", "description": "Volume 0..100" }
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
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let percent = args
                .get("percent")
                .and_then(|v| v.as_i64())
                .map(|p| p as i32);
            if action.as_deref() != Some("get")
                && let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::DeviceToggle,
                        "Change master audio volume",
                        action
                            .clone()
                            .or_else(|| percent.map(|p| format!("{p}%")))
                            .unwrap_or_default(),
                        vec![],
                        "",
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined volume change." });
            }

            let res =
                tokio::task::spawn_blocking(move || com_volume_op(action.as_deref(), percent))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
            match res {
                Ok((lvl, muted)) => {
                    json!({ "success": true, "volume_percent": lvl, "muted": muted })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

fn com_volume_op(action: Option<&str>, percent: Option<i32>) -> Result<(i32, bool), String> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = hr.is_ok();
        let res = (|| -> Result<(i32, bool), String> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
            let epv: IAudioEndpointVolume = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("Activate IAudioEndpointVolume: {e}"))?;

            match action {
                Some("mute") => epv
                    .SetMute(true, std::ptr::null())
                    .map_err(|e| e.to_string())?,
                Some("unmute") => epv
                    .SetMute(false, std::ptr::null())
                    .map_err(|e| e.to_string())?,
                Some("up") => {
                    let cur = epv
                        .GetMasterVolumeLevelScalar()
                        .map_err(|e| e.to_string())?;
                    let next = (cur + 0.1).clamp(0.0, 1.0);
                    epv.SetMasterVolumeLevelScalar(next, std::ptr::null())
                        .map_err(|e| e.to_string())?;
                }
                Some("down") => {
                    let cur = epv
                        .GetMasterVolumeLevelScalar()
                        .map_err(|e| e.to_string())?;
                    let next = (cur - 0.1).clamp(0.0, 1.0);
                    epv.SetMasterVolumeLevelScalar(next, std::ptr::null())
                        .map_err(|e| e.to_string())?;
                }
                _ => {
                    if let Some(pct) = percent {
                        let _ = epv.SetMute(false, std::ptr::null());
                        let next = (pct as f32 / 100.0).clamp(0.0, 1.0);
                        epv.SetMasterVolumeLevelScalar(next, std::ptr::null())
                            .map_err(|e| e.to_string())?;
                    }
                }
            }

            let cur = epv
                .GetMasterVolumeLevelScalar()
                .map_err(|e| e.to_string())?;
            let muted: BOOL = epv.GetMute().map_err(|e| e.to_string())?;
            Ok(((cur * 100.0).round() as i32, muted.as_bool()))
        })();
        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

pub struct MediaControlTool;
impl Tool for MediaControlTool {
    fn id(&self) -> &'static str {
        "control_media"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "Send Windows media playback transport keys (play_pause, next, previous, stop)."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": { "action": { "type": "string", "enum": ["play_pause", "next", "previous", "stop"] } },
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
            let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let vk = match action {
                "play_pause" => VK_MEDIA_PLAY_PAUSE,
                "next" => VK_MEDIA_NEXT_TRACK,
                "previous" => VK_MEDIA_PREV_TRACK,
                "stop" => VK_MEDIA_STOP,
                _ => return json!({ "success": false, "error": "Unsupported media action" }),
            };
            if let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::DeviceToggle,
                        "Control media playback",
                        action,
                        vec![],
                        "",
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined media control." });
            }
            send_vk_tap(vk);
            json!({ "success": true, "action": action })
        })
    }
}

pub(crate) fn send_vk_tap(vk: VIRTUAL_KEY) {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: KEYEVENTF_EXTENDEDKEY,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        },
    ];
    let _activity = crate::activity::input();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

pub struct OpenFileTool;
impl Tool for OpenFileTool {
    fn id(&self) -> &'static str {
        "open_file"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "Open a file inside Documents\\Gestu or a shared folder in its default Windows app."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(raw) = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "path is required" });
            };
            let target = resolve_open_target(raw, ctx);
            let Some(file_path) = target else {
                return json!({
                    "success": false,
                    "error": format!("File not found or outside workspace/shared folders: {raw}")
                });
            };
            let hpath = HSTRING::from(file_path.as_os_str());
            let hinst =
                unsafe { ShellExecuteW(None, w!("open"), &hpath, None, None, SW_SHOWNORMAL) };
            if (hinst.0 as isize) <= 32 {
                return json!({ "success": false, "error": "ShellExecuteW failed to open file" });
            }
            json!({ "success": true, "windows_path": file_path.display().to_string() })
        })
    }
}

fn resolve_open_target(raw: &str, ctx: &ToolContext) -> Option<std::path::PathBuf> {
    let p = Path::new(raw);
    if !p.is_absolute() {
        let ws_candidate = ctx.workspace_dir.join(p);
        if let Ok(canon) = std::fs::canonicalize(&ws_candidate)
            && canon.is_file()
            && let Ok(ws_canon) = std::fs::canonicalize(&ctx.workspace_dir)
            && canon.starts_with(ws_canon)
        {
            return Some(canon);
        }
    } else if let Ok(canon) = std::fs::canonicalize(p)
        && canon.is_file()
        && let Ok(ws_canon) = std::fs::canonicalize(&ctx.workspace_dir)
        && canon.starts_with(ws_canon)
    {
        return Some(canon);
    }

    let resolver = ScopedHostFileResolver::new(ctx.settings.clone());
    resolver
        .resolve(Some(raw), false)
        .ok()
        .filter(|r| r.path.is_file())
        .map(|r| r.path)
}

const CF_UNICODETEXT: u32 = 13;
const MAX_CLIPBOARD_READ_BYTES: usize = 64 * 1024;
const MAX_CLIPBOARD_WRITE_BYTES: usize = 256 * 1024;

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(h_wnd_new_owner: *mut std::ffi::c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(u_format: u32) -> *mut std::ffi::c_void;
    fn SetClipboardData(u_format: u32, h_mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self, String> {
        for attempt in 0..8 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            if attempt < 7 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        Err("Windows clipboard is currently locked by another application. Retry shortly.".into())
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

struct GlobalLockGuard(HGLOBAL);

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalUnlock(self.0);
        }
    }
}

fn truncate_clipboard_text(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn read_clipboard_unicode_text(max_bytes: usize) -> Result<Value, String> {
    let _guard = ClipboardGuard::open()?;
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
        return Ok(json!({
            "success": true,
            "empty": true,
            "text": "",
            "char_count": 0,
            "byte_len": 0,
            "truncated": false,
        }));
    }
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return Ok(json!({
            "success": true,
            "empty": true,
            "text": "",
            "char_count": 0,
            "byte_len": 0,
            "truncated": false,
        }));
    }
    let hglobal = HGLOBAL(handle);
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return Err("Failed to lock Windows clipboard memory.".into());
    }
    let _unlock = GlobalLockGuard(hglobal);
    let alloc_bytes = unsafe { GlobalSize(hglobal) };
    let max_units = alloc_bytes / std::mem::size_of::<u16>();
    let full_text = if max_units == 0 {
        String::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), max_units) };
        let nul_pos = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
        String::from_utf16_lossy(&slice[..nul_pos])
    };
    let total_chars = full_text.chars().count();
    let total_bytes = full_text.len();
    let (capped, truncated) = truncate_clipboard_text(&full_text, max_bytes);
    let mut out = json!({
        "success": true,
        "empty": capped.is_empty(),
        "text": capped,
        "char_count": capped.chars().count(),
        "byte_len": capped.len(),
        "truncated": truncated,
    });
    if truncated {
        out["total_chars"] = json!(total_chars);
        out["total_bytes"] = json!(total_bytes);
    }
    Ok(out)
}

fn write_clipboard_unicode_text(text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .ok_or("Clipboard text size overflow.")?;

    let _guard = ClipboardGuard::open()?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err("Failed to clear Windows clipboard.".into());
    }
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }
        .map_err(|e| format!("GlobalAlloc failed for clipboard write: {e}"))?;
    let ptr = unsafe { GlobalLock(hmem) };
    if ptr.is_null() {
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        return Err("GlobalLock failed for clipboard write.".into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        let _ = GlobalUnlock(hmem);
    }
    let set = unsafe { SetClipboardData(CF_UNICODETEXT, hmem.0) };
    if set.is_null() {
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        return Err("SetClipboardData failed.".into());
    }
    // Ownership of `hmem` transfers to Windows upon SetClipboardData success; do not free it.
    Ok(())
}

pub struct DesktopClipboardReadTool;
impl Tool for DesktopClipboardReadTool {
    fn id(&self) -> &'static str {
        "desktop_clipboard_read"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read current plain text (CF_UNICODETEXT) from the Windows clipboard (capped at 64 KB).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "max_bytes": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 65536,
                        "description": "Optional UTF-8 byte cap (default 65536)"
                    }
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
            if !ctx.still_allowed(self) {
                return json!({ "success": false, "error": "Clipboard reading is disabled." });
            }
            let max_bytes = args
                .get("max_bytes")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, MAX_CLIPBOARD_READ_BYTES))
                .unwrap_or(MAX_CLIPBOARD_READ_BYTES);
            let _reading = crate::activity::reading();
            match tokio::task::spawn_blocking(move || read_clipboard_unicode_text(max_bytes))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
            {
                Ok(val) => val,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct DesktopClipboardWriteTool;
impl Tool for DesktopClipboardWriteTool {
    fn id(&self) -> &'static str {
        "desktop_clipboard_write"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Write plain text (CF_UNICODETEXT) to the Windows clipboard.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Plain text to place on the Windows clipboard (max 256 KB)"
                    }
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
            if !ctx.still_allowed(self) {
                return json!({ "success": false, "error": "Clipboard writing is disabled." });
            }
            let Some(text) = args.get("text").and_then(Value::as_str).map(str::to_string) else {
                return json!({ "success": false, "error": "text is required" });
            };
            if text.len() > MAX_CLIPBOARD_WRITE_BYTES {
                return json!({
                    "success": false,
                    "error": format!("Clipboard text exceeds {} byte limit.", MAX_CLIPBOARD_WRITE_BYTES)
                });
            }
            if let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::DesktopControl,
                        "Desktop control: write clipboard text",
                        format!("{} characters", text.chars().count()),
                        vec![],
                        "",
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined clipboard write." });
            }
            let char_count = text.chars().count();
            let byte_len = text.len();
            match tokio::task::spawn_blocking(move || write_clipboard_unicode_text(&text))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
            {
                Ok(()) => json!({
                    "success": true,
                    "char_count": char_count,
                    "byte_len": byte_len,
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub fn windows_device_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DeviceStateTool),
        Arc::new(BatteryStatusTool),
        Arc::new(SetVolumeTool),
        Arc::new(MediaControlTool),
        Arc::new(OpenFileTool),
        Arc::new(DesktopClipboardReadTool),
        Arc::new(DesktopClipboardWriteTool),
    ]
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;

    #[test]
    fn windows_device_registers_clipboard_tools_with_expected_effects() {
        let tools = windows_device_tools();
        let read = tools
            .iter()
            .find(|t| t.id() == "desktop_clipboard_read")
            .expect("desktop_clipboard_read registered");
        assert_eq!(read.effect(), ToolEffect::ReadOnly);
        assert!(read.schema().parameters["properties"]["max_bytes"].is_object());

        let write = tools
            .iter()
            .find(|t| t.id() == "desktop_clipboard_write")
            .expect("desktop_clipboard_write registered");
        assert_eq!(write.effect(), ToolEffect::World);
        assert!(write.schema().parameters["properties"]["text"].is_object());
        assert_eq!(write.schema().parameters["required"], json!(["text"]));
    }

    #[test]
    fn truncate_clipboard_text_respects_utf8_boundaries_and_cap() {
        let (same, trunc) = truncate_clipboard_text("hello", 64);
        assert_eq!(same, "hello");
        assert!(!trunc);

        // Multi-byte emoji (4 bytes each): cap at 5 bytes should cleanly keep 1 emoji (4 bytes).
        let (capped, trunc) = truncate_clipboard_text("😀😀", 5);
        assert_eq!(capped, "😀");
        assert!(trunc);

        let large = "a".repeat(MAX_CLIPBOARD_READ_BYTES + 123);
        let (capped_large, trunc_large) = truncate_clipboard_text(&large, MAX_CLIPBOARD_READ_BYTES);
        assert_eq!(capped_large.len(), MAX_CLIPBOARD_READ_BYTES);
        assert!(trunc_large);
    }

    #[tokio::test]
    async fn clipboard_write_validates_missing_and_oversized_text_before_os_call() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        let missing = DesktopClipboardWriteTool.execute(json!({}), &ctx).await;
        assert_eq!(missing["success"], false);
        assert_eq!(missing["error"], "text is required");

        let huge = "x".repeat(MAX_CLIPBOARD_WRITE_BYTES + 1);
        let oversized = DesktopClipboardWriteTool
            .execute(json!({"text": huge}), &ctx)
            .await;
        assert_eq!(oversized["success"], false);
        assert!(
            oversized["error"]
                .as_str()
                .unwrap_or("")
                .contains("byte limit")
        );

        let read_res = DesktopClipboardReadTool.execute(json!({}), &ctx).await;
        assert_eq!(read_res["success"], true, "{read_res}");
        assert!(read_res["text"].is_string());
        assert!(read_res["truncated"].is_boolean());
    }
}
