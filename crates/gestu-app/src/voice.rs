//! Hands-free voice conversation (Android's voice chat mode): listen, send what was said when the
//! speaker finishes, read the reply aloud, then listen again — until the user stops it.
//!
//! Listening stops while Gestu thinks and speaks, so the reply is never heard back as the next
//! question.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::state::{AppController, UiNotification};

/// Where the conversation is, for the composer's voice strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePhase {
    Off,
    Listening,
    Thinking,
    Speaking,
}

impl AppController {
    pub fn voice_mode(&self) -> bool {
        self.voice_mode.load(Ordering::SeqCst)
    }

    pub fn voice_phase(&self) -> VoicePhase {
        if !self.voice_mode() {
            VoicePhase::Off
        } else if self.is_speaking_msg_id.read().expect("spk").is_some() {
            VoicePhase::Speaking
        } else if self.is_streaming.load(Ordering::SeqCst) {
            VoicePhase::Thinking
        } else {
            VoicePhase::Listening
        }
    }

    /// Starts or ends a voice conversation.
    pub fn toggle_voice_mode(self: &Arc<Self>) {
        let on = !self.voice_mode();
        self.voice_mode.store(on, Ordering::SeqCst);
        if on {
            self.resume_voice_listening();
        } else {
            if self.is_dictating.load(Ordering::SeqCst) {
                self.toggle_dictation();
            }
            self.stop_speaking();
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Listens for the next turn, when a conversation is on and nothing else is happening.
    pub fn resume_voice_listening(self: &Arc<Self>) {
        if self.voice_mode()
            && !self.is_dictating.load(Ordering::SeqCst)
            && !self.is_streaming.load(Ordering::SeqCst)
            && self.is_speaking_msg_id.read().expect("spk").is_none()
        {
            self.toggle_dictation();
        }
    }

    /// A finished utterance during a conversation: stop listening and send it as the next turn.
    /// Returns false when no conversation is on, so dictation fills the composer as usual.
    pub fn voice_take_utterance(self: &Arc<Self>, text: &str) -> bool {
        if !self.voice_mode() {
            return false;
        }
        self.stt.stop();
        self.is_dictating.store(false, Ordering::SeqCst);
        *self.dictation_partial.write().expect("dp") = String::new();
        self.send_user_message(text.to_string());
        true
    }
}
