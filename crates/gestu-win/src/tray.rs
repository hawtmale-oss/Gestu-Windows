use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muda::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tokio::sync::mpsc;
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    TranslateMessage, WM_QUIT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    NewChat,
    Settings,
    Quit,
}

/// Runs `tray-icon` + `muda` on a dedicated Win32 message thread so tray events and context
/// menu clicks are decoupled from GPUI's own window loop.
pub struct SystemTrayController {
    thread_id: Arc<Mutex<Option<u32>>>,
    shutdown: Arc<AtomicBool>,
    win32_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl SystemTrayController {
    pub fn start(icon_png_bytes: &'static [u8]) -> (Self, mpsc::UnboundedReceiver<TrayAction>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let thread_id = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));
        let tid_ref = thread_id.clone();
        let shutdown_ref = shutdown.clone();

        let win32_handle = std::thread::Builder::new()
            .name("gestu-tray-win32".into())
            .spawn(move || {
                // Force creation of the Win32 thread message queue before publishing our thread ID
                // so `PostThreadMessageW(..., WM_QUIT, ...)` from `Drop` always succeeds.
                unsafe {
                    let mut init_msg = MSG::default();
                    let _ = PeekMessageW(&mut init_msg, None, 0, 0, PM_NOREMOVE);
                    *tid_ref.lock().unwrap_or_else(|e| e.into_inner()) = Some(GetCurrentThreadId());
                }

                if shutdown_ref.load(Ordering::SeqCst) {
                    return;
                }

                let icon = decode_tray_icon(icon_png_bytes);
                let open_item = MenuItem::new("Open Gestu", true, None);
                let new_chat_item = MenuItem::new("New Chat", true, None);
                let settings_item = MenuItem::new("Settings", true, None);
                let quit_item = MenuItem::new("Quit", true, None);

                let open_id = open_item.id().clone();
                let new_id = new_chat_item.id().clone();
                let settings_id = settings_item.id().clone();
                let quit_id = quit_item.id().clone();

                let menu = Menu::new();
                let _ = menu.append(&open_item);
                let _ = menu.append(&new_chat_item);
                let _ = menu.append(&settings_item);
                let _ = menu.append(&PredefinedMenuItem::separator());
                let _ = menu.append(&quit_item);

                let mut builder = TrayIconBuilder::new()
                    .with_tooltip("Gestu")
                    .with_menu(Box::new(menu));
                if let Some(ic) = icon {
                    builder = builder.with_icon(ic);
                }
                let tray: Option<TrayIcon> = builder.build().ok();

                let menu_rx = MenuEvent::receiver().clone();
                let tray_rx = TrayIconEvent::receiver().clone();
                let tx_menu = tx.clone();
                let shutdown_events = shutdown_ref.clone();
                let events_handle = std::thread::Builder::new()
                    .name("gestu-tray-events".into())
                    .spawn(move || {
                        run_tray_event_poll_loop(
                            &shutdown_events,
                            Duration::from_millis(40),
                            || {
                                if let Ok(ev) = menu_rx.try_recv() {
                                    map_menu_id(
                                        &ev.id,
                                        &open_id,
                                        &new_id,
                                        &settings_id,
                                        &quit_id,
                                        &tx_menu,
                                    );
                                }
                                if let Ok(
                                    TrayIconEvent::Click {
                                        button: MouseButton::Left,
                                        ..
                                    }
                                    | TrayIconEvent::DoubleClick {
                                        button: MouseButton::Left,
                                        ..
                                    },
                                ) = tray_rx.try_recv()
                                {
                                    let _ = tx_menu.send(TrayAction::Open);
                                }
                            },
                        );
                    })
                    .ok();

                unsafe {
                    let mut msg = MSG::default();
                    while !shutdown_ref.load(Ordering::SeqCst)
                        && GetMessageW(&mut msg, None, 0, 0).as_bool()
                    {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                // Drop the TrayIcon immediately on the Win32 thread so `Shell_NotifyIconW(NIM_DELETE)`
                // removes the notification-area icon cleanly before the process exits.
                drop(tray);

                shutdown_ref.store(true, Ordering::SeqCst);
                if let Some(handle) = events_handle {
                    let _ = handle.join();
                }
            })
            .ok();

        (
            Self {
                thread_id,
                shutdown,
                win32_handle: Mutex::new(win32_handle),
            },
            rx,
        )
    }

    /// Signals the Win32 tray thread to exit and waits for `TrayIcon::drop` (`NIM_DELETE`)
    /// so no ghost icon lingers in the Windows notification area. Safe to call multiple times.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(tid) = *self.thread_id.lock().unwrap_or_else(|e| e.into_inner()) {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, Default::default(), Default::default());
            }
        }
        let handle = self
            .win32_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

pub(crate) fn run_tray_event_poll_loop<F>(
    shutdown: &AtomicBool,
    interval: Duration,
    mut poll_once: F,
) where
    F: FnMut(),
{
    while !shutdown.load(Ordering::SeqCst) {
        poll_once();
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(interval);
    }
}

impl Drop for SystemTrayController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn map_menu_id(
    id: &MenuId,
    open_id: &MenuId,
    new_id: &MenuId,
    settings_id: &MenuId,
    quit_id: &MenuId,
    tx: &mpsc::UnboundedSender<TrayAction>,
) {
    if id == open_id {
        let _ = tx.send(TrayAction::Open);
    } else if id == new_id {
        let _ = tx.send(TrayAction::NewChat);
    } else if id == settings_id {
        let _ = tx.send(TrayAction::Settings);
    } else if id == quit_id {
        let _ = tx.send(TrayAction::Quit);
    }
}

fn decode_tray_icon(png_bytes: &[u8]) -> Option<Icon> {
    // Prefer the native multi-resolution PE icon (#1, compiled from gestu.ico)
    // sized to SM_CXSMICON x SM_CYSMICON so the notification area renders the
    // crisp DPI-matched frame rather than downscaling a 256x256 RGBA bitmap.
    if let Ok(icon) = Icon::from_resource(1, None) {
        return Some(icon);
    }
    let img = image::load_from_memory(png_bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

/// Escapes XML special characters (`&`, `<`, `>`, `"`, `'`) and strips disallowed XML 1.0 control
/// characters so interpolated strings cannot break or inject XML or PowerShell single-quoted
/// string literals.
pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c < '\x20' && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn build_toast_script(title: &str, body: &str) -> String {
    let esc_title = escape_xml(title);
    let esc_body = escape_xml(body);
    format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; \
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
         $xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{esc_title}</text><text>{esc_body}</text></binding></visual></toast>'); \
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Gestu').Show($toast)"
    )
}

/// S9e: true when this process owns the foreground window.
pub fn own_window_is_foreground() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == std::process::id()
    }
}

/// S9e: toast only when our window is NOT in front (Zed pattern:
/// notify only when the status isn't already on screen). Returns
/// true when the toast was shown.
pub fn show_windows_toast_if_unfocused(title: &str, body: &str) -> bool {
    if own_window_is_foreground() {
        return false;
    }
    show_windows_toast(title, body);
    true
}

/// Dispatches a non-blocking Windows toast notification using PowerShell WinRT ToastNotificationManager.
pub fn show_windows_toast(title: &str, body: &str) {
    let script = build_toast_script(title, body);
    let encoded = gestu_tools::powershell::encode_powershell_utf16le(&script);
    std::thread::Builder::new()
        .name("gestu-toast".into())
        .spawn(move || {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_check_does_not_panic() {
        // In the test harness the foreground window is never ours;
        // the contract is simply: callable, returns a bool.
        let _ = own_window_is_foreground();
    }

    #[test]
    fn tray_icon_decodes_bundled_png_cleanly() {
        let icon = decode_tray_icon(include_bytes!("../../../assets/icons/gestu-icon.png"));
        assert!(
            icon.is_some(),
            "tray icon decoder must produce a valid Icon"
        );
    }
}
