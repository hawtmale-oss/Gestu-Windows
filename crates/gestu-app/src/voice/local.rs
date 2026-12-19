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
            .map(|n| (n.get() / 2).clamp(1, 6) as u32).unwrap_or(4),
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

impl AppController {
    pub(crate) fn voice_setup_issue(&self) -> Option<String> {
        if self.settings.voice_conversational_agent()
            && !self.settings.local_voice_model().is_empty()
        {
            None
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
            let this = self.clone();
            self.runtime.spawn(async move {
                if this.settings.local_voice_model().is_empty() {
                    this.voice_llama.shutdown().await;
                    let _ = this.ui_tx.send(UiNotification::Refresh);
                }
            });
        } else {
            self.settings.set_voice_conversational_agent(true);
            self.warm_voice_model();
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub(crate) fn warm_voice_model(&self) {
        let path = self.settings.local_voice_model();
        if path.is_empty() || !self.settings.voice_conversational_agent() {
            return;
        }
        let chat = self.local_llama.clone();
        let voice = self.voice_llama.clone();
        let settings = self.settings.clone();
        let ui = self.ui_tx.clone();
        self.runtime.spawn(async move {
            let selected = || settings.local_voice_model() == path && settings.voice_conversational_agent();
            if !selected() {
                return;
            }
            chat.prepare_voice_device(|| {
                let instances = settings.configured_service_instances();
                let id = settings.current_service_id();
                instances.iter().find(|i| i.instance_id == id).or_else(|| instances.first())
                    .is_some_and(|i| service_by_id(&i.service_id).is_on_device)
            }).await;
            if !selected() { return; }
            let load = voice.ensure_started(&path, None);
            tokio::pin!(load);
            let status = loop {
                tokio::select! {
                    result = &mut load => break result,
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {
                        let _ = ui.send(UiNotification::Refresh);
                    }
                }
            };
            if let Err(error) = status
                && selected()
            {
                let _ = ui.send(UiNotification::StatusMessage(format!(
                    "Local voice model unavailable. {error}"
                )));
            }
            let _ = ui.send(UiNotification::Refresh);
        });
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
