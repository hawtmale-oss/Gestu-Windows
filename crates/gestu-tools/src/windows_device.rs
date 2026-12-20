use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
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
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: KEYEVENTF_KEYUP,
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

pub fn windows_device_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DeviceStateTool),
        Arc::new(BatteryStatusTool),
        Arc::new(SetVolumeTool),
        Arc::new(MediaControlTool),
        Arc::new(OpenFileTool),
    ]
}
