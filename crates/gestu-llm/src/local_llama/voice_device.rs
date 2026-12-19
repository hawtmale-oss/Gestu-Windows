//! Chat has priority over the GPU. The only cross-engine lock order is
//! chat inference -> voice inference -> server lifecycle. Never stop a stream.
use super::*;

pub(super) fn cpu_config(cfg: &mut LlamaLaunchConfig) {
    cfg.gpu_layers = 0;
    cfg.vram_headroom_mb = 0;
    cfg.kv_cache_in_ram = true;
    cfg.extra_args
        .extend(["--device", "none", "--no-op-offload", "--no-kv-offload"].map(String::from));
    // A dedicated CPU binary avoids even creating a CUDA context.
    if let Some(path) = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .map(|dir| dir.join("llama").join("llama-server.exe"))
        })
        .filter(|exe| exe.is_file() && is_bundled_cpu_runner(exe))
    {
        cfg.server_executable_path = path.to_string_lossy().into_owned();
    }
}

impl LocalLlamaEngine {
    /// The two engines never share a server, slot, model selection or prompt cache.
    pub fn pair_voice(&self, voice: &Self, local_chat: bool) {
        assert!(!Arc::ptr_eq(&self.inner, &voice.inner));
        voice.inner.dedicated_voice.store(true, Ordering::Release);
        self.inner
            .voice_peer
            .set(Arc::downgrade(&voice.inner))
            .expect("voice already paired");
        voice.inner.base_start_port.store(8189, Ordering::Release);
        voice
            .inner
            .voice_cpu_only
            .store(local_chat, Ordering::Release);
    }

    fn voice_peer(&self) -> Option<Self> {
        self.inner
            .voice_peer
            .get()?
            .upgrade()
            .map(|inner| Self { inner })
    }

    /// Called with the chat inference lock held, including for scheduled and
    /// agent turns that did not go through the model picker.
    pub(super) async fn reserve_chat_device(&self) {
        if let Some(voice) = self.voice_peer() {
            voice.place_voice(true).await;
        }
    }

    async fn place_voice(&self, cpu: bool) {
        if self.inner.voice_cpu_only.load(Ordering::Acquire) == cpu {
            return;
        }
        let _finish_reply = self.inner.inference_lock.lock().await;
        // Mark the new placement only once the previous process is gone.
        self.shutdown_gguf_only().await;
        self.inner.voice_cpu_only.store(cpu, Ordering::Release);
    }

    /// Re-read the selection after waiting for a running chat turn. A queued
    /// cloud switch must not unload a newer local selection, or a shared hub.
    pub async fn prepare_voice_device(&self, local_selected: impl FnOnce() -> bool) {
        let Some(voice) = self.voice_peer() else {
            return;
        };
        let _finish_chat = self.inner.inference_lock.lock().await;
        let cfg = self.config();
        if local_selected() || cfg.share_on_lan {
            voice.place_voice(true).await;
        } else if voice.inner.voice_cpu_only.load(Ordering::Acquire) {
            self.shutdown().await;
            voice.place_voice(false).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn switching_waits_for_speech_and_releases_gpu_only_after_chat() {
        let chat = LocalLlamaEngine::new(Client::new(), Default::default());
        let voice = LocalLlamaEngine::new(Client::new(), Default::default());
        chat.pair_voice(&voice, false);
        let reply = voice.inner.inference_lock.lock().await;
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                chat.prepare_voice_device(|| true)
            )
            .await
            .is_err()
        );
        assert_eq!(
            voice.effective_launch_config().preferred_backend(),
            HardwareBackend::Gpu
        );
        drop(reply);
        chat.prepare_voice_device(|| true).await;
        let cpu = voice.effective_launch_config();
        assert_eq!(cpu.gpu_layers, 0);
        assert!(cpu.extra_args.iter().any(|v| v == "--no-op-offload"));
        assert_eq!(
            chat.effective_launch_config().preferred_backend(),
            HardwareBackend::Gpu
        );
        let running = chat.inner.inference_lock.lock().await;
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                chat.prepare_voice_device(|| false)
            )
            .await
            .is_err()
        );
        drop(running);
        chat.prepare_voice_device(|| false).await;
        assert_eq!(
            voice.effective_launch_config().preferred_backend(),
            HardwareBackend::Gpu
        );
        // A scheduled local task also gets exclusive use.
        chat.reserve_chat_device().await;
        assert_eq!(voice.effective_launch_config().gpu_layers, 0);
    }
}
