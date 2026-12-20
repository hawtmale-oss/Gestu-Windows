use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_PAUSE, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_HOTKEY, WM_QUIT,
};

pub const HOTKEY_ID: i32 = 0x6E57;

/// Registers the global `Ctrl+Alt+Space` toggle hotkey (`HOTKEY_ID = 0x6E57`) on a dedicated
/// Win32 message thread, unregistering cleanly on `Drop`.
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

        std::thread::Builder::new()
            .name("gestu-hotkey".into())
            .spawn(move || unsafe {
                *tid_ref.lock().unwrap_or_else(|e| e.into_inner()) = Some(GetCurrentThreadId());
                let ok = RegisterHotKey(
                    None,
                    HOTKEY_ID,
                    MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                    VK_SPACE.0 as u32,
                )
                .is_ok();
                if !ok {
                    tracing::warn!("Could not register global Ctrl+Alt+Space hotkey");
                }
                let stop = RegisterHotKey(
                    None,
                    HOTKEY_ID + 1,
                    MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                    VK_PAUSE.0 as u32,
                )
                .is_ok();
                if !stop {
                    tracing::warn!("Ctrl+Alt+Pause unavailable for control stop");
                }
                let mut msg = MSG::default();
                while !shutdown_ref.load(Ordering::SeqCst)
                    && GetMessageW(&mut msg, None, 0, 0).as_bool()
                {
                    if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID {
                        let _ = tx.send(());
                    } else if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID + 1 {
                        gestu_llm::control::interrupt();
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if ok {
                    let _ = UnregisterHotKey(None, HOTKEY_ID);
                }
                if stop {
                    let _ = UnregisterHotKey(None, HOTKEY_ID + 1);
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
