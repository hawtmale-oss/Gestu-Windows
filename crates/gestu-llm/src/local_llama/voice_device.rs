//! A standalone engine (CLI) is unrestricted. Desktop explicitly arms only one
//! model at a time, including requests that bypass the Chat picker.
use super::*;

impl LocalLlamaEngine {
    pub fn mark_voice(&self) {
        self.inner.dedicated_voice.store(true, Ordering::Release);
        self.inner.base_start_port.store(8189, Ordering::Release);
    }

    pub fn permit_only(&self, path: &str) {
        *write_recover(&self.inner.permitted_model) = Some(path.to_owned());
    }

    pub fn permits(&self, path: &str) -> bool {
        read_recover(&self.inner.permitted_model)
            .as_ref()
            .is_none_or(|wanted| !wanted.is_empty() && wanted.eq_ignore_ascii_case(path.trim()))
    }

    pub(super) fn check_selection(&self, path: &str) -> Result<(), LocalLlamaError> {
        if self.permits(path) {
            Ok(())
        } else {
            Err(LocalLlamaError::Paused)
        }
    }

    pub async fn unload_when_idle(&self) {
        let _idle = self.inner.inference_lock.lock().await;
        self.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_engines_cannot_start_from_stale_requests() {
        let engine = LocalLlamaEngine::new(Client::new(), Default::default());
        assert!(engine.permits("cli.gguf"));
        engine.permit_only("");
        assert!(!engine.permits(""));
        assert!(!engine.permits("previous.gguf"));
        engine.permit_only("selected.gguf");
        assert!(engine.permits("selected.gguf"));
        assert!(!engine.permits("previous.gguf"));
    }
}
