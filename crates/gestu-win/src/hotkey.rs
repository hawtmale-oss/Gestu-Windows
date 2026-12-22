use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VIRTUAL_KEY, VK_BACK,
    VK_ESCAPE, VK_PAUSE, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    TranslateMessage, WM_HOTKEY, WM_QUIT,
};

pub const HOTKEY_ID: i32 = 0x6E57;
pub const STOP_PAUSE_HOTKEY_ID: i32 = HOTKEY_ID + 1;
pub const STOP_BACKSPACE_HOTKEY_ID: i32 = HOTKEY_ID + 2;
pub const STOP_ESCAPE_HOTKEY_ID: i32 = HOTKEY_ID + 3;

/// Human-readable emergency-stop shortcut label for settings & tooltips (laptop-friendly
/// `Ctrl+Alt+Backspace` alongside desktop `Ctrl+Alt+Pause`).
pub const EMERGENCY_STOP_HOTKEY_LABEL: &str = "Ctrl+Alt+Backspace or Ctrl+Alt+Pause";

/// Global emergency-stop hotkeys: `(hotkey_id, virtual_key, label, warn_if_unavailable)`.
const STOP_HOTKEYS: &[(i32, VIRTUAL_KEY, &str, bool)] = &[
    (STOP_PAUSE_HOTKEY_ID, VK_PAUSE, "Ctrl+Alt+Pause", true),
    (
        STOP_BACKSPACE_HOTKEY_ID,
        VK_BACK,
        "Ctrl+Alt+Backspace",
        true,
    ),
    // Best-effort secondary laptop stop shortcut (some Windows shells reserve Ctrl+Alt+Esc).
    (STOP_ESCAPE_HOTKEY_ID, VK_ESCAPE, "Ctrl+Alt+Esc", false),
];

/// Returns `true` if `id` is any registered desktop-control emergency-stop hotkey.
pub const fn is_stop_hotkey_id(id: i32) -> bool {
    matches!(
        id,
        STOP_PAUSE_HOTKEY_ID | STOP_BACKSPACE_HOTKEY_ID | STOP_ESCAPE_HOTKEY_ID
    )
}

/// Registers the global `Ctrl+Alt+Space` toggle hotkey (`HOTKEY_ID = 0x6E57`) and the global
/// desktop-control emergency-stop hotkeys (`Ctrl+Alt+Pause`, `Ctrl+Alt+Backspace`, and
/// best-effort `Ctrl+Alt+Esc`) on a dedicated Win32 message thread, unregistering cleanly on
/// `Drop`.
pub struct GlobalHotkey {
    thread_id: Arc<Mutex<Option<u32>>>,
    shutdown: Arc<AtomicBool>,
}

impl GlobalHotkey {
    pub fn register_ctrl_alt_space() -> (Self, mpsc::UnboundedReceiver<()>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let thread_id = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));
        let tid_ref = thread_id.clone();
        let shutdown_ref = shutdown.clone();
        let handover = crate::single_instance::is_elevated_handover_launch();

        std::thread::Builder::new()
            .name("gestu-hotkey".into())
            .spawn(move || unsafe {
                // Force creation of the Win32 thread message queue before publishing the thread ID
                // so a prompt Drop -> PostThreadMessageW(WM_QUIT) is never dropped.
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                *tid_ref.lock().unwrap_or_else(|e| e.into_inner()) = Some(GetCurrentThreadId());

                if shutdown_ref.load(Ordering::SeqCst) {
                    return;
                }

                let mut ok = RegisterHotKey(
                    None,
                    HOTKEY_ID,
                    MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                    VK_SPACE.0 as u32,
                )
                .is_ok();
                // During elevated handover, the exiting non-elevated instance may take a moment
                // after releasing SingleInstanceGuard to finish tearing down its hotkey thread.
                if !ok && handover {
                    for _ in 0..15 {
                        if shutdown_ref.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                        ok = RegisterHotKey(
                            None,
                            HOTKEY_ID,
                            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                            VK_SPACE.0 as u32,
                        )
                        .is_ok();
                        if ok {
                            break;
                        }
                    }
                }
                if !ok {
                    tracing::warn!("Could not register global Ctrl+Alt+Space hotkey");
                }

                let mut registered_stop = Vec::with_capacity(STOP_HOTKEYS.len());
                for &(id, vk, label, warn_on_fail) in STOP_HOTKEYS {
                    if RegisterHotKey(None, id, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, vk.0 as u32)
                        .is_ok()
                    {
                        registered_stop.push(id);
                    } else if warn_on_fail {
                        tracing::warn!("{label} unavailable for control stop");
                    } else {
                        tracing::debug!("{label} unavailable for optional control stop");
                    }
                }

                while !shutdown_ref.load(Ordering::SeqCst)
                    && GetMessageW(&mut msg, None, 0, 0).as_bool()
                {
                    if msg.message == WM_HOTKEY {
                        let id = msg.wParam.0 as i32;
                        if id == HOTKEY_ID {
                            let _ = tx.send(());
                        } else if is_stop_hotkey_id(id) {
                            gestu_llm::control::interrupt();
                        }
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if ok {
                    let _ = UnregisterHotKey(None, HOTKEY_ID);
                }
                for id in registered_stop {
                    let _ = UnregisterHotKey(None, id);
                }
            })
            .ok();

        (
            Self {
                thread_id,
                shutdown,
            },
            rx,
        )
    }
}

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(tid) = *self.thread_id.lock().unwrap_or_else(|e| e.into_inner()) {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, Default::default(), Default::default());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_hotkeys_include_laptop_friendly_bindings_with_unique_ids() {
        assert!(!is_stop_hotkey_id(HOTKEY_ID));
        assert!(is_stop_hotkey_id(STOP_PAUSE_HOTKEY_ID));
        assert!(is_stop_hotkey_id(STOP_BACKSPACE_HOTKEY_ID));
        assert!(is_stop_hotkey_id(STOP_ESCAPE_HOTKEY_ID));
        assert!(!is_stop_hotkey_id(HOTKEY_ID + 99));

        let mut ids = std::collections::HashSet::new();
        ids.insert(HOTKEY_ID);
        for &(id, _, _, _) in STOP_HOTKEYS {
            assert!(ids.insert(id), "duplicate hotkey id {id:#x}");
            assert!(is_stop_hotkey_id(id));
        }

        assert!(STOP_HOTKEYS.iter().any(|(_, vk, _, _)| *vk == VK_PAUSE));
        assert!(STOP_HOTKEYS.iter().any(|(_, vk, _, _)| *vk == VK_BACK));
        assert!(STOP_HOTKEYS.iter().any(|(_, vk, _, _)| *vk == VK_ESCAPE));

        assert!(EMERGENCY_STOP_HOTKEY_LABEL.contains("Ctrl+Alt+Backspace"));
        assert!(EMERGENCY_STOP_HOTKEY_LABEL.contains("Ctrl+Alt+Pause"));
    }

    #[test]
    fn global_hotkey_registers_and_drops_cleanly() {
        let (hotkey, _rx) = GlobalHotkey::register_ctrl_alt_space();
        std::thread::sleep(Duration::from_millis(40));
        drop(hotkey);
    }
}
