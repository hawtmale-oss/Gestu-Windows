//! Independent, opt-in on-device model for conversation and narration.
use super::*;
use gestu_llm::engine::ChatTurnEngine;
use gestu_llm::local_llama::{KvCacheQuant, LlamaLaunchConfig, is_mmproj_filename};

pub(super) struct VoiceRoute {
    pub engine: Arc<ChatTurnEngine>,
    pub candidate: ProviderCandidate,
    pub local: bool,
}

pub(crate) fn config(main: LlamaLaunchConfig) -> LlamaLaunchConfig {
    // Inherit local binary discovery only. A configured LAN hub, bearer key,
    // vision projector or shared server belongs to the main service.
    LlamaLaunchConfig {
        server_executable_path: main.server_executable_path,
        models_dir: main.models_dir,
        extra_model_dirs: main.extra_model_dirs,
        context_tokens: 32_768,
        auto_context: false,
        max_output_tokens: 320,
        threads: std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(1, 6) as u32)
            .unwrap_or(4),
        idle_unload_minutes: 0,
        kv_cache_quant: KvCacheQuant::Q8_0,
        flash_attention: true,
        vision_projector_enabled: false,
        ram_cache_mb: 512,
        cache_reuse_tokens: 0,
        vram_headroom_mb: 1536,
        reuse_existing_server: false,
        extra_args: vec!["--reasoning".into(), "off".into()],
        ..Default::default()
    }
}

pub(crate) fn voice_file(path: &std::path::Path) -> bool {
    path.is_absolute()
        && path
            .file_name()
            .and_then(|v| v.to_str())
            .is_some_and(|s| s.to_ascii_lowercase().ends_with(".gguf") && !is_mmproj_filename(s))
}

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
                Some("voice" | "off" | "idle")
            )
    }
    pub(crate) fn local_voice_selected(&self) -> bool {
        self.settings.voice_conversational_agent()
            && !self.settings.local_voice_model().is_empty()
            && match self.settings.get_string(SLOT).as_deref() {
                Some("voice") => true,
                Some("off" | "chat" | "idle") => false,
                _ => !self.active_is_local(),
            }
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
        if self.voice_mode() && self.local_voice_selected() {
            self.end_voice_session();
        }
        self.switch_local("off", String::new());
    }
    pub(crate) fn pause_local_voice(&self) {
        if !self.local_chat_selected() {
            self.switch_local("idle", String::new());
        }
    }
    pub(crate) fn resume_local_voice(&self) {
        let voice = self.settings.local_voice_model();
        if !voice.is_empty() && self.settings.voice_conversational_agent() {
            self.switch_local("voice", voice);
        }
    }
    pub(crate) fn warm_voice_model(&self) {
        if self.local_voice_selected() && self.local_load_elapsed().is_none() {
            if self.voice_llama.status_snapshot().state == LocalEngineState::Ready
                && self.voice_llama.permits(&self.settings.local_voice_model())
            {
                return;
            }
            self.resume_local_voice();
        }
    }
    pub(crate) fn restore_local_slot(&self, warm: bool) {
        if self.local_chat_selected() {
            let path = self.selected_local_model();
            if warm {
                self.warm_up_local_model();
            } else {
                self.local_llama.permit_only(&path);
            }
        } else if self.local_voice_selected() {
            if warm {
                self.warm_voice_model();
            } else {
                self.voice_llama
                    .permit_only(&self.settings.local_voice_model());
            }
        }
    }
    pub(crate) fn chat_model_changed(&self) {
        if self.active_is_local() {
            self.dialogue.interrupt();
            self.warm_up_local_model();
        } else if self.settings.get_string(SLOT).as_deref() != Some("off") {
            if self.settings.voice_conversational_agent()
                && !self.settings.local_voice_model().is_empty()
            {
                self.resume_local_voice();
            } else {
                self.switch_local("idle", String::new());
            }
        }
        if self.settings.local_voice_model().is_empty() && self.voice_mode() {
            self.end_voice_session();
        }
    }
    pub fn warm_up_local_model(&self) {
        if !self.active_is_local() {
            return;
        }
        if self.voice_mode() && !self.settings.local_voice_model().is_empty() {
            self.end_voice_session();
        }
        let path = self.selected_local_model();
        self.switch_local("chat", path);
    }
    fn switch_local(&self, mode: &'static str, path: String) {
        let slot = self.local_slot.clone();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let chat = self.local_llama.clone();
        let voice = self.voice_llama.clone();
        let ui = self.ui_tx.clone();
        {
            let mut request = crate::turn_runtime::lock_recover(&slot.request);
            if let Some(last) = request.replace(tx) {
                let _ = last.send(true);
            }
            slot.generation.fetch_add(1, Ordering::SeqCst);
            // Close both gates synchronously. No pending call can resurrect
            // the old model while the new process is being prepared.
            chat.permit_only("");
            voice.permit_only("");
            self.settings.put_string(SLOT, mode);
            *write_recover(&slot.started) = Some(Instant::now());
            *write_recover(&slot.issue) = None;
        }
        let _ = ui.send(UiNotification::Refresh);
        self.runtime.spawn(async move {
            let _serial = slot.switching.lock().await;
            if *rx.borrow() {return;}
            let operation = async {
                if mode != "voice" {voice.unload_when_idle().await;}
                if mode != "chat" {chat.unload_when_idle().await;}
                if mode=="idle" || mode=="off" {return Ok(());}
                let engine = if mode=="voice" {&voice} else {&chat};
                if path.is_empty() || (std::path::Path::new(&path).is_absolute() && !std::path::Path::new(&path).exists()) {
                    engine.unload_when_idle().await;
                    return Err(format!("Choose an existing local {mode} model."));
                }
                {
                    let _request = crate::turn_runtime::lock_recover(&slot.request);
                    if *rx.borrow() {return Ok(());}
                    engine.permit_only(&path);
                }
                engine.ensure_started(&path,Some(&rx)).await.map(|_|()).map_err(|e|e.to_string())
            };
            tokio::pin!(operation);
            let result = loop {
                tokio::select! {
                    result=&mut operation=>break result,
                    _=tokio::time::sleep(Duration::from_millis(400))=>{let _=ui.send(UiNotification::Refresh);}
                }
            };
            let _request=crate::turn_runtime::lock_recover(&slot.request);
            if *rx.borrow() {return;}
            *write_recover(&slot.started)=None;
            if let Err(reason)=result {
                let msg = format!("Local {mode} model unavailable. {reason}");
                *write_recover(&slot.issue)=Some(msg.clone());
                let _=ui.send(UiNotification::StatusMessage(msg));
            }
            let _=ui.send(UiNotification::Refresh);
        });
    }
}

impl AppController {
    pub(crate) fn voice_setup_issue(&self) -> Option<String> {
        if self.settings.voice_conversational_agent()
            && !self.settings.local_voice_model().is_empty()
        {
            if self.local_voice_selected() {
                None
            } else {
                Some("Local voice is paused. Load it in Settings → Local AI to switch from local chat.".into())
            }
        } else {
            self.chat_setup_issue()
        }
    }

    pub(super) fn voice_route(&self) -> Option<VoiceRoute> {
        let model_id = self.settings.local_voice_model();
        if model_id.is_empty() {
            return Some(VoiceRoute {
                candidate: self.voice_narrator_candidate(true)?,
                engine: self.engine.clone(),
                local: false,
            });
        }
        if !self.local_voice_selected() {
            return None;
        }
        Some(VoiceRoute {
            candidate: ProviderCandidate {
                instance_id: "litert".into(),
                service: service_by_id("litert"),
                credentials: ServiceCredentials {
                    model_id,
                    api_key: String::new(),
                    base_url: String::new(),
                    thinking_effort: "off".into(),
                    is_managed_route: false,
                    is_free_managed_route: false,
                },
                fallback_display_name: Some("Local voice agent".into()),
            },
            engine: self.local_voice_engine.clone(),
            local: true,
        })
    }

    pub(crate) fn select_voice_model(self: &Arc<Self>, path: Option<PathBuf>) {
        let path = match path {
            Some(p) if voice_file(&p) && p.is_file() => p.to_string_lossy().into_owned(),
            Some(_) => {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(
                    "Choose a local GGUF language model for voice.".into(),
                ));
                return;
            }
            None => String::new(),
        };
        if self.dialogue.busy() || read_recover(&self.is_speaking_msg_id).is_some() {
            self.stop_speaking();
        }
        self.settings.set_local_voice_model(&path);
        if path.is_empty() {
            self.pause_local_voice();
        } else {
            self.settings.set_voice_conversational_agent(true);
            self.resume_local_voice();
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_engine_stays_on_this_pc_even_when_chat_uses_a_hub() {
        let cfg = config(LlamaLaunchConfig {
            external_server_url: "https://example.invalid".into(),
            external_server_api_key: "test".into(),
            share_on_lan: true,
            lan_api_key: "test".into(),
            extra_args: vec!["--host".into(), "0.0.0.0".into()],
            ..Default::default()
        });
        assert!(!cfg.share_on_lan && !cfg.reuse_existing_server);
        assert!(cfg.external_server_url.is_empty() && cfg.external_server_api_key.is_empty());
        assert!(cfg.lan_api_key.is_empty());
        assert_eq!(cfg.idle_unload_minutes, 0);
        assert_eq!(cfg.context_tokens, 32768);
        assert!(!cfg.vision_projector_enabled);
        assert!(!cfg.extra_args.contains(&"0.0.0.0".to_string()));
        assert!(!voice_file(&std::env::temp_dir().join("mmproj-F16.gguf")));
        assert!(voice_file(&std::env::temp_dir().join("voice.GGUF")));
    }
}
