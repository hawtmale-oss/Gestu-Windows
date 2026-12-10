//! Hands-free voice conversation (Android's voice chat mode): listen, send what was said when the
//! speaker finishes, read the reply aloud, then listen again — until the user stops it.
//!
//! Listening stops while Gestu thinks and speaks, so the reply is never heard back as the next
//! question.

use std::sync::Arc;
use crate::turn_runtime::{read_recover, write_recover};
use std::sync::atomic::Ordering;
use std::time::Duration;

use gestu_storage::models::{ChatMessage, ChatRole};

use crate::state::{AppController, UiNotification};

/// Maximum consecutive silent STT restarts before hands-free voice mode stops cleanly.
pub const MAX_SILENT_VOICE_RESTARTS: usize = 3;

/// Where the conversation is, for the composer's voice strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePhase {
    Off,
    Listening,
    Thinking,
    Speaking,
}

/// Pure voice-phase calculation. Inspects `is_dictating` so a stopped or dead microphone never
/// falsely reports [`VoicePhase::Listening`].
pub fn compute_voice_phase(
    voice_mode: bool,
    is_speaking: bool,
    is_streaming: bool,
    is_dictating: bool,
) -> VoicePhase {
    if !voice_mode {
        VoicePhase::Off
    } else if is_speaking {
        VoicePhase::Speaking
    } else if is_streaming {
        VoicePhase::Thinking
    } else if is_dictating {
        VoicePhase::Listening
    } else {
        VoicePhase::Off
    }
}

/// Exponential backoff delay for silent STT restarts (`1..=MAX_SILENT_VOICE_RESTARTS`),
/// returning `None` once the consecutive restart cap is exceeded.
pub fn silent_restart_backoff(consecutive_attempt: usize) -> Option<Duration> {
    if consecutive_attempt == 0 || consecutive_attempt > MAX_SILENT_VOICE_RESTARTS {
        return None;
    }
    Some(Duration::from_millis(300 * (1u64 << (consecutive_attempt - 1))))
}

/// Determines whether an appended message should be auto-spoken, returning sanitized natural prose
/// when eligible. Skips intermediate assistant turns with tool calls, status notes, non-assistant
/// roles, and replies whose sanitized speech text is empty (e.g. pure `gestu-ui` / `gestu-widget`).
pub fn should_auto_speak_message(
    msg: &ChatMessage,
    read_replies_aloud: bool,
    voice_mode: bool,
) -> Option<String> {
    if !read_replies_aloud && !voice_mode {
        return None;
    }
    if msg.role != ChatRole::Assistant || msg.status_note || !msg.tool_calls().is_empty() {
        return None;
    }
    let sanitized = gestu_win::tts::sanitize_for_speech(&msg.text());
    if sanitized.trim().is_empty() {
        None
    } else {
        Some(sanitized)
    }
}

impl AppController {
    pub fn voice_mode(&self) -> bool {
        self.voice_mode.load(Ordering::SeqCst)
    }

    pub fn voice_phase(&self) -> VoicePhase {
        compute_voice_phase(
            self.voice_mode(),
            read_recover(&self.is_speaking_msg_id).is_some(),
            self.is_streaming.load(Ordering::SeqCst),
            self.is_dictating.load(Ordering::SeqCst),
        )
    }

    /// Starts or ends a voice conversation.
    pub fn toggle_voice_mode(self: &Arc<Self>) {
        let on = !self.voice_mode();
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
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
            && read_recover(&self.is_speaking_msg_id).is_none()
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
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
        self.stt.stop();
        self.is_dictating.store(false, Ordering::SeqCst);
        *write_recover(&self.dictation_partial) = String::new();
        self.send_user_message(text.to_string());
        true
    }

    /// Handles an STT failure cleanly so hands-free voice mode never stays stuck in a zombie state.
    pub(crate) fn handle_stt_error(&self, err: &str) {
        self.is_dictating.store(false, Ordering::SeqCst);
        *write_recover(&self.dictation_partial) = String::new();
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
        let was_voice = self.voice_mode.swap(false, Ordering::SeqCst);
        let msg = if was_voice {
            format!("Voice stopped: {err}")
        } else {
            format!("Dictation: {err}")
        };
        let _ = self.ui_tx.send(UiNotification::StatusMessage(msg));
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Handles an STT session stop. In hands-free voice mode when idle, auto-restarts dictation
    /// with capped backoff (at most [`MAX_SILENT_VOICE_RESTARTS`] consecutive silent restarts).
    pub(crate) fn handle_stt_stopped(self: &Arc<Self>) {
        self.is_dictating.store(false, Ordering::SeqCst);
        *write_recover(&self.dictation_partial) = String::new();

        let should_recover = self.voice_mode()
            && !self.is_streaming.load(Ordering::SeqCst)
            && read_recover(&self.is_speaking_msg_id).is_none();

        if should_recover {
            let attempt = self.voice_silent_restarts.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(delay) = silent_restart_backoff(attempt) {
                let this = Arc::clone(self);
                self.runtime.spawn(async move {
                    tokio::time::sleep(delay).await;
                    if this.voice_mode()
                        && !this.is_dictating.load(Ordering::SeqCst)
                        && !this.is_streaming.load(Ordering::SeqCst)
                        && read_recover(&this.is_speaking_msg_id).is_none()
                    {
                        this.resume_voice_listening();
                    }
                });
            } else {
                self.voice_mode.store(false, Ordering::SeqCst);
                self.voice_silent_restarts.store(0, Ordering::SeqCst);
                let _ = self.ui_tx.send(UiNotification::StatusMessage(
                    "Voice stopped: microphone stopped after repeated silence.".into(),
                ));
            }
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_storage::models::MessagePart;

    fn make_msg(role: ChatRole, parts: Vec<MessagePart>, status_note: bool) -> ChatMessage {
        ChatMessage {
            id: "m1".into(),
            role,
            parts,
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        }
    }

    #[test]
    fn voice_phase_never_claims_listening_when_mic_is_stopped() {
        assert_eq!(compute_voice_phase(false, false, false, true), VoicePhase::Off);
        assert_eq!(compute_voice_phase(true, true, true, true), VoicePhase::Speaking);
        assert_eq!(compute_voice_phase(true, false, true, false), VoicePhase::Thinking);
        assert_eq!(compute_voice_phase(true, false, false, true), VoicePhase::Listening);
        // Critical regression test: voice_mode=true with dead/stopped mic must NOT report Listening!
        assert_eq!(compute_voice_phase(true, false, false, false), VoicePhase::Off);
    }

    #[test]
    fn silent_restart_backoff_is_capped_at_three_attempts() {
        assert_eq!(silent_restart_backoff(0), None);
        assert_eq!(silent_restart_backoff(1), Some(Duration::from_millis(300)));
        assert_eq!(silent_restart_backoff(2), Some(Duration::from_millis(600)));
        assert_eq!(silent_restart_backoff(3), Some(Duration::from_millis(1200)));
        assert_eq!(silent_restart_backoff(4), None);
        assert_eq!(silent_restart_backoff(10), None);
    }

    #[test]
    fn auto_speak_skips_tool_call_turns_and_sanitizes_fences() {
        // Intermediate assistant turn with a ToolCall must be skipped!
        let tool_turn = make_msg(
            ChatRole::Assistant,
            vec![
                MessagePart::Text("Let me check your files.".into()),
                MessagePart::ToolCall {
                    id: "tc1".into(),
                    name: "fs_list".into(),
                    arguments: "{}".into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                },
            ],
            false,
        );
        assert_eq!(should_auto_speak_message(&tool_turn, true, true), None);

        // Pure fenced gestu-ui / gestu-widget reply sanitizes to empty and is skipped.
        let widget_only = make_msg(
            ChatRole::Assistant,
            vec![MessagePart::Text(
                "```gestu-widget\n<p>hello</p>\n```".into(),
            )],
            false,
        );
        assert_eq!(should_auto_speak_message(&widget_only, true, false), None);

        // Final assistant reply with prose + fenced block speaks only the sanitized prose.
        let final_reply = make_msg(
            ChatRole::Assistant,
            vec![MessagePart::Text(
                "Here is the **chart** you asked for:\n```gestu-ui\n{\"type\":\"card\"}\n```"
                    .into(),
            )],
            false,
        );
        let spoken = should_auto_speak_message(&final_reply, false, true).expect("should speak");
        assert!(spoken.contains("Here is the chart you asked for"));
        assert!(!spoken.contains("gestu-ui"));
        assert!(!spoken.contains("\"type\""));

        // Status note or disabled settings are never spoken.
        let note = make_msg(
            ChatRole::Assistant,
            vec![MessagePart::Text("Error: timeout".into())],
            true,
        );
        assert_eq!(should_auto_speak_message(&note, true, true), None);
        assert_eq!(should_auto_speak_message(&final_reply, false, false), None);
    }
}
