//! Single local chat model slot lifecycle.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::state::{AppController, UiNotification};
use crate::turn_runtime::{read_recover, write_recover};

const SLOT: &str = "windows_local_model_slot";

#[derive(Default)]
pub(crate) struct LocalSlot {
    request: std::sync::Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    switching: tokio::sync::Mutex<()>,
    started: std::sync::RwLock<Option<Instant>>,
    issue: std::sync::RwLock<Option<String>>,
    generation: AtomicU64,
}

impl AppController {
    pub(crate) fn local_chat_selected(&self) -> bool {
        self.active_is_local()
            && !matches!(
                self.settings.get_string(SLOT).as_deref(),
                Some("off" | "idle")
            )
    }

    pub(crate) fn local_load_elapsed(&self) -> Option<u64> {
        read_recover(&self.local_slot.started)
            .as_ref()
            .map(|t| t.elapsed().as_secs())
    }

    pub(crate) fn local_load_issue(&self) -> Option<String> {
        read_recover(&self.local_slot.issue).clone()
    }

    pub(crate) fn selection_generation(&self) -> u64 {
        self.local_slot.generation.load(Ordering::SeqCst)
    }

    pub(crate) fn unload_all_local(&self) {
        self.switch_local("off", String::new());
    }

    pub(crate) fn restore_local_slot(&self, warm: bool) {
        if self.local_chat_selected() {
            let path = self.selected_local_model();
            if warm {
                self.warm_up_local_model();
            } else {
                self.local_llama.permit_only(&path);
            }
        }
    }

    pub(crate) fn chat_model_changed(&self) {
        if self.active_is_local() {
            self.warm_up_local_model();
        } else if self.settings.get_string(SLOT).as_deref() != Some("off") {
            self.switch_local("idle", String::new());
        }
    }

    pub fn warm_up_local_model(&self) {
        if !self.active_is_local() {
            return;
        }
        let path = self.selected_local_model();
        self.switch_local("chat", path);
    }

    fn switch_local(&self, mode: &'static str, path: String) {
        let slot = self.local_slot.clone();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let chat = self.local_llama.clone();
        let ui = self.ui_tx.clone();
        {
            let mut request = crate::turn_runtime::lock_recover(&slot.request);
            if let Some(last) = request.replace(tx) {
                let _ = last.send(true);
            }
            slot.generation.fetch_add(1, Ordering::SeqCst);
            // Close the gate synchronously so no pending call can resurrect
            // the old model while the new process is being prepared.
            chat.permit_only("");
            self.settings.put_string(SLOT, mode);
            *write_recover(&slot.started) = Some(Instant::now());
            *write_recover(&slot.issue) = None;
        }
        let _ = ui.send(UiNotification::Refresh);
        self.runtime.spawn(async move {
            let _serial = slot.switching.lock().await;
            if *rx.borrow() {
                return;
            }
            let operation = async {
                if mode != "chat" {
                    chat.unload_when_idle().await;
                }
                if mode == "idle" || mode == "off" {
                    return Ok(());
                }
                if path.is_empty()
                    || (std::path::Path::new(&path).is_absolute()
                        && !std::path::Path::new(&path).exists())
                {
                    chat.unload_when_idle().await;
                    return Err(format!("Choose an existing local {mode} model."));
                }
                {
                    let _request = crate::turn_runtime::lock_recover(&slot.request);
                    if *rx.borrow() {
                        return Ok(());
                    }
                    chat.permit_only(&path);
                }
                chat.ensure_started(&path, Some(&rx))
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            };
            tokio::pin!(operation);
            let result = loop {
                tokio::select! {
                    result = &mut operation => break result,
                    _ = tokio::time::sleep(Duration::from_millis(400)) => {
                        let _ = ui.send(UiNotification::Refresh);
                    }
                }
            };
            let _request = crate::turn_runtime::lock_recover(&slot.request);
            if *rx.borrow() {
                return;
            }
            *write_recover(&slot.started) = None;
            if let Err(reason) = result {
                let msg = format!("Local {mode} model unavailable. {reason}");
                *write_recover(&slot.issue) = Some(msg.clone());
                let _ = ui.send(UiNotification::StatusMessage(msg));
            }
            let _ = ui.send(UiNotification::Refresh);
        });
    }
}
