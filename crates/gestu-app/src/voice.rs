//! Voice chat listens between turns and speaks replies through local TTS.

pub(crate) mod overlay;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gestu_storage::models::{ChatMessage, ChatRole};
#[cfg(test)]
use gestu_storage::models::MessagePart;
use gestu_win::speech::{JENNY_LABEL, asr_catalog, audio, catalog, pack, store};

use crate::state::{AppController, AppRoute, UiNotification};
use crate::turn_runtime::{read_recover, write_recover};

/// Converts internal tool identifiers into friendly status labels for the Voice Card and ticker.
pub fn humanize_tool_name(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    let friendly = match lower.as_str() {
        "browser_screenshot" => "checking the browser screen",
        "browser_snapshot" => "reading the page layout",
        "browser_click" => "clicking on the page",
        "browser_type" => "typing into the browser",
        "browser_scroll" => "scrolling the page",
        "browser_navigate" => "opening a web page",
        "browser_tabs" => "managing browser tabs and profiles",
        "browser_eval" => "inspecting the page",
        "desktop_screenshot" => "checking the screen",
        "desktop_ui_tree" => "inspecting the window",
        "desktop_ui_action" => "interacting with a control",
        "desktop_list_apps" => "listing installed apps",
        "desktop_list_windows" => "checking open windows",
        "desktop_active_window" => "checking the active window",
        "desktop_window" => "managing a window",
        "desktop_launch_app" => "opening an app",
        "desktop_clipboard_read" => "reading the clipboard",
        "desktop_clipboard_write" => "copying to the clipboard",
        "desktop_scroll" => "scrolling the window",
        "desktop_click" | "desktop_drag" | "desktop_move_mouse" => "interacting with the window",
        "desktop_type_text" | "desktop_press_keys" => "entering keyboard input",
        "web_search" => "searching the web",
        "web_fetch" => "reading a web page",
        "fs_read" | "fs_list" | "fs_search" => "inspecting your files",
        "fs_edit" | "fs_write" | "apply_patch" => "updating files",
        "execute_shell_command" => "running a command",
        "skill_create" => "creating a new skill",
        "skill_load" | "skill_list" => "checking skills",
        "git_status" | "git_diff" | "git_log" => "checking git status",
        "git_commit" => "committing changes",
        "memory_search" | "memory_recall" => "checking saved memory",
        "memory_store" | "memory_learn" => "saving to memory",
        _ => "",
    };
    if !friendly.is_empty() {
        return friendly.to_string();
    }
    lower.replace(['_', '-'], " ")
}

/// Maximum consecutive silent STT restarts before hands-free voice mode stops cleanly.
pub const MAX_SILENT_VOICE_RESTARTS: usize = 3;

/// Where the conversation is, for the composer's voice strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePhase {
    Off,
    Starting,
    Waiting,
    Processing,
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
    Some(Duration::from_millis(
        300 * (1u64 << (consecutive_attempt - 1)),
    ))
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
    let sanitized = gestu_win::tts::prepare_conversational_speech(&msg.text());
    if sanitized.trim().is_empty() {
        None
    } else {
        Some(sanitized)
    }
}

/// Ephemeral only. Never arm a microphone from a saved preference at launch.
#[derive(Default)]
pub struct VoiceCapture {
    pub(crate) meter: overlay::Meter,
    pub ready: AtomicBool,
    /// True while the speech worker is running final offline transcription (`SttEvent::Processing`).
    /// Strictly a visual/status flag for `"Transcribing…"` — never blocks dispatching `SttEvent::Final`.
    pub processing: AtomicBool,
    /// True in persistent-mic sessions once a `FINAL:` utterance (or spoken reply) has moved the
    /// worker into `Mode::Commands` until `RESUME` returns it to `Mode::Listening`.
    pub turn_dispatched: AtomicBool,
    pub hands_free: AtomicBool,
    /// True when the local Sherpa worker stays alive across turns (both Hands-Free & Voice Chat).
    pub persistent_mic: AtomicBool,
    pub waiting: AtomicBool,
    // Explicit sleep, leaving voice, and changing chat invalidate outstanding reports.
    report_session: AtomicU64,
    /// True after a barge-in interrupt while an agent turn is still running so the mic listens
    /// immediately for the user's next / steering command.
    pub barge_in: AtomicBool,
    /// A spoken update finished while the agent is still at work.
    pub between_updates: AtomicBool,
    /// An actual user utterance takes priority over scheduled narration.
    pub hearing_user: AtomicBool,
}

impl VoiceCapture {
    /// Only work begun in an awake conversation can break automatic quiet standby.
    pub(crate) fn report_session(&self) -> Option<u64> {
        let session = self.report_session.load(Ordering::SeqCst);
        (!self.waiting.load(Ordering::SeqCst)).then_some(session)
    }

    pub(crate) fn can_report(&self, session: Option<u64>) -> bool {
        match session {
            Some(id) => self.report_session.load(Ordering::SeqCst) == id,
            None => !self.waiting.load(Ordering::SeqCst),
        }
    }

    pub(crate) fn enter_standby(&self, explicit: bool) {
        self.waiting.store(true, Ordering::SeqCst);
        if explicit {
            self.report_session.fetch_add(1, Ordering::SeqCst);
        }
        self.mark_ready(false);
        self.barge_in.store(false, Ordering::SeqCst);
        self.between_updates.store(false, Ordering::SeqCst);
    }

    pub fn reset(&self) {
        self.report_session.fetch_add(1, Ordering::SeqCst);
        self.meter.clear();
        self.ready.store(false, Ordering::SeqCst);
        self.processing.store(false, Ordering::SeqCst);
        self.turn_dispatched.store(false, Ordering::SeqCst);
        self.waiting.store(false, Ordering::SeqCst);
        self.hands_free.store(false, Ordering::SeqCst);
        self.persistent_mic.store(false, Ordering::SeqCst);
        self.barge_in.store(false, Ordering::SeqCst);
        self.between_updates.store(false, Ordering::SeqCst);
        self.hearing_user.store(false, Ordering::SeqCst);
    }

    pub fn user_has_floor(&self) -> bool {
        self.hearing_user.load(Ordering::SeqCst) || self.processing.load(Ordering::SeqCst)
    }

    pub fn listen_during_turn(&self) -> bool {
        self.barge_in.load(Ordering::SeqCst) || self.between_updates.load(Ordering::SeqCst)
    }

    pub fn playback_started(&self) {
        self.meter.clear();
        self.between_updates.store(false, Ordering::SeqCst);
        self.barge_in.store(false, Ordering::SeqCst);
        self.ready.store(false, Ordering::SeqCst);
        if self.persistent_mic.load(Ordering::SeqCst) {
            self.turn_dispatched.store(true, Ordering::SeqCst);
        }
    }

    pub fn playback_finished(&self, streaming: bool) {
        if !self.waiting.load(Ordering::SeqCst) {
            self.between_updates.store(streaming, Ordering::SeqCst);
        }
    }

    /// Updates state when the speech worker emits `READY` or `CONTROL:AWAKE`.
    pub fn mark_ready(&self, awake: bool) {
        self.meter.clear();
        self.hearing_user.store(false, Ordering::SeqCst);
        if awake {
            self.waiting.store(false, Ordering::SeqCst);
        }
        self.ready.store(true, Ordering::SeqCst);
        self.processing.store(false, Ordering::SeqCst);
        self.turn_dispatched.store(false, Ordering::SeqCst);
    }

    /// Updates state when the speech worker begins offline final transcription (`PROCESSING`).
    pub fn mark_processing(&self) {
        self.meter.clear();
        self.ready.store(false, Ordering::SeqCst);
        self.processing.store(true, Ordering::SeqCst);
    }

    /// Claims a `FINAL:` utterance in persistent-mic mode. Always clears the visual `processing`
    /// flag and returns `true` iff this utterance should be dispatched to the active model.
    pub fn try_claim_persistent_turn(&self) -> bool {
        self.processing.store(false, Ordering::SeqCst);
        if self.waiting.load(Ordering::SeqCst) || self.turn_dispatched.swap(true, Ordering::SeqCst)
        {
            return false;
        }
        self.ready.store(false, Ordering::SeqCst);
        true
    }

    /// Returns whether a persistent-mic worker currently in `Commands` mode should be resumed to
    /// `Listening`. A user speaking or being transcribed must never be reset.
    pub fn take_resume_needed(&self) -> bool {
        if self.waiting.load(Ordering::SeqCst) || self.user_has_floor() {
            return false;
        }
        self.turn_dispatched.swap(false, Ordering::SeqCst)
    }

    fn phase(&self, current: VoicePhase) -> VoicePhase {
        if current == VoicePhase::Off {
            return current;
        }
        if self.waiting.load(Ordering::SeqCst) {
            return if self.ready.load(Ordering::SeqCst) {
                VoicePhase::Waiting
            } else {
                VoicePhase::Starting
            };
        }
        if self.listen_during_turn() && current == VoicePhase::Thinking {
            return if self.processing.load(Ordering::SeqCst) {
                VoicePhase::Processing
            } else if self.ready.load(Ordering::SeqCst) {
                VoicePhase::Listening
            } else {
                VoicePhase::Starting
            };
        }
        if current != VoicePhase::Listening {
            return current;
        }
        if self.processing.load(Ordering::SeqCst) {
            VoicePhase::Processing
        } else if !self.ready.load(Ordering::SeqCst) {
            VoicePhase::Starting
        } else {
            current
        }
    }
}

#[derive(Default)]
pub struct SpeechPack {
    pub ready: AtomicBool,
    pub installing: AtomicBool,
    pub percent: AtomicU8,
    pub cancel: AtomicBool,
    /// Currently downloading Sherpa-ONNX catalog voice id (if any).
    pub downloading_voice_id: std::sync::RwLock<Option<String>>,
    /// Per-voice catalog download percent (`0..=100`).
    pub voice_percent: AtomicU8,
    /// Cancel signal for the active per-voice catalog download.
    pub voice_cancel: AtomicBool,
    /// Currently downloading Sherpa-ONNX offline ASR model id (if any).
    pub downloading_asr_id: std::sync::RwLock<Option<String>>,
    /// Per-ASR model download percent (`0..=100`).
    pub asr_percent: AtomicU8,
    /// Cancel signal for the active ASR model download.
    pub asr_cancel: AtomicBool,
    /// Cached Windows microphone input devices (populated off-UI-thread via `cpal`).
    pub input_devices: std::sync::RwLock<Vec<String>>,
    /// Cached Windows system default microphone name.
    pub default_input_device: std::sync::RwLock<Option<String>>,
}

fn normalize_voice_phrase(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn strip_voice_fillers(norm: &str) -> String {
    let mut words = norm.split_whitespace().collect::<Vec<_>>();
    loop {
        match words.as_slice() {
            ["hey", "gestu", ..] | ["hey", "jenny", ..] | ["all", "right", ..] => {
                words.drain(..2);
            }
            [first, ..]
                if matches!(
                    *first,
                    "uh" | "um"
                        | "er"
                        | "erm"
                        | "oh"
                        | "ah"
                        | "eh"
                        | "hm"
                        | "hmm"
                        | "well"
                        | "so"
                        | "yeah"
                        | "aye"
                        | "right"
                        | "ok"
                        | "okay"
                        | "alright"
                        | "please"
                        | "no"
                        | "hey"
                        | "cheers"
                        | "gestu"
                        | "jenny"
                ) =>
            {
                words.remove(0);
            }
            _ => break,
        }
    }
    while let Some(last) = words.last() {
        if matches!(*last, "please" | "now" | "mate" | "cheers" | "gestu" | "jenny") {
            words.pop();
        } else {
            break;
        }
    }
    words.join(" ")
}

/// Hard hardware-mic mute commands that turn off voice capture completely even when
/// `wake_word_always_on` is enabled.
pub fn is_hard_mute_phrase(text: &str) -> bool {
    let norm = normalize_voice_phrase(text);
    let is_core = |s: &str| {
        matches!(
            s,
            "mute mic"
                | "mute the mic"
                | "mute microphone"
                | "turn off mic"
                | "turn off the mic"
                | "turn off voice"
                | "switch off voice"
                | "shut off voice"
        )
    };
    is_core(&norm) || is_core(&strip_voice_fillers(&norm))
}

pub fn is_sleep_phrase(text: &str) -> bool {
    let norm = normalize_voice_phrase(text);
    let is_core = |s: &str| {
        matches!(
            s,
            "go to sleep" | "sleep now" | "go on standby" | "standby"
        )
    };
    is_core(&norm) || is_core(&strip_voice_fillers(&norm))
}

/// Spoken narration-stop phrases ("stop dictating", "stop talking", "be quiet", "shut up") that
/// must stop playback and keep the floor open without ever being sent as a prompt to the LLM.
pub fn is_narration_stop_phrase(text: &str) -> bool {
    let norm = normalize_voice_phrase(text);
    let is_core = |s: &str| {
        matches!(
            s,
            "stop dictating"
                | "stop dictating to me"
                | "stop dictating please"
                | "stop dictation"
                | "stopped dictating"
                | "and stop dictating"
                | "and stopped dictating"
                | "stop talking"
                | "stop talking to me"
                | "stop talking please"
                | "stopped talking"
                | "and stop talking"
                | "and stopped talking"
                | "stop speaking"
                | "stop speaking to me"
                | "stop reading"
                | "stop reading to me"
                | "stop narrating"
                | "quit talking"
                | "don t talk"
                | "dont talk"
                | "be quiet"
                | "be quiet please"
                | "quiet please"
                | "quiet down"
                | "shut up"
                | "stop it"
                | "stop there"
                | "please stop"
                | "okay stop"
                | "ok stop"
                | "hey stop"
                | "gestu stop"
                | "stop gestu"
                | "jenny stop"
                | "stop jenny"
                | "cut it out"
        )
    };
    is_core(&norm) || is_core(&strip_voice_fillers(&norm))
}

/// Strips an explicit leading narration-stop cue ("stop dictating, go to sleep" /
/// "stop dictating to me, check OBS") even if TTS just finished moments ago.
pub fn narration_stop_remainder(text: &str) -> Option<&str> {
    let mut trimmed = text.trim();
    for filler in ["alright", "okay", "ok", "right", "er", "erm", "uh", "um"] {
        if let Some(prefix) = trimmed.get(..filler.len())
            && prefix.eq_ignore_ascii_case(filler)
        {
            let rest = &trimmed[filler.len()..];
            if rest.chars().next().is_some_and(|c| !c.is_alphanumeric()) {
                trimmed = rest.trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | '—')
                });
                break;
            }
        }
    }
    for cue in [
        "stop dictating to me",
        "stop dictating please",
        "stop dictating",
        "stopped dictating",
        "stop dictation",
        "stop talking to me",
        "stop talking please",
        "stop talking",
        "stopped talking",
        "stop speaking to me",
        "stop speaking",
        "stop reading to me",
        "stop reading",
        "stop narrating",
        "quit talking",
        "be quiet please",
        "be quiet",
        "quiet down",
        "shut up",
    ] {
        if let Some(prefix) = trimmed.get(..cue.len())
            && prefix.eq_ignore_ascii_case(cue)
        {
            let rest = &trimmed[cue.len()..];
            if !rest.starts_with(char::is_alphanumeric) {
                let rem = rest.trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | '—')
                });
                let tail_only = rem.trim_matches(|c: char| !c.is_alphanumeric());
                if matches!(
                    tail_only.to_ascii_lowercase().as_str(),
                    "please" | "now" | "gestu" | "jenny" | "mate" | "to me" | "to me please"
                ) {
                    return Some("");
                }
                return Some(rem);
            }
        }
    }
    None
}

pub fn is_end_phrase(text: &str) -> bool {
    if is_hard_mute_phrase(text) {
        return true;
    }
    let norm = normalize_voice_phrase(text);
    let is_core = |s: &str| {
        matches!(
            s,
            "chill out"
                | "chillout"
                | "chill"
                | "chill out gestu"
                | "chill out jenny"
                | "chill it"
                | "she ll out"
                | "shall out"
                | "shell out"
                | "enough"
                | "that s enough"
                | "thats enough"
                | "that s all"
                | "thats all"
                | "all done"
                | "i m done"
                | "im done"
                | "we re done"
                | "leave it"
                | "stop recording"
                | "stop listening"
                | "stop listenin"
                | "stopped listening"
                | "soft listening"
                | "stop voice"
                | "end voice"
                | "end voice chat"
                | "end voice mode"
                | "goodbye gestu"
                | "bye gestu"
                | "stop voice chat"
        )
    };
    is_core(&norm) || is_core(&strip_voice_fillers(&norm))
}

/// Action taken when releasing the active voice floor (soft end / hard mute).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceReleaseAction {
    /// Keep the already-running persistent speech worker warm in `Mode::Waiting` (0ms restart).
    KeepWarmStandby { notify_worker: bool },
    /// Arm background wake-word standby cleanly.
    StartBackgroundStandby,
    /// Fully shut down the voice session and stop the microphone.
    EndSession,
}

/// Pure decision function for [`AppController::release_voice_floor_or_end`].
pub fn decide_voice_release_action(
    hard_mute: bool,
    wake_word_always_on: bool,
    speech_pack_ready: bool,
    voice_mode: bool,
    persistent_mic: bool,
    is_dictating: bool,
    worker_already_waiting: bool,
) -> VoiceReleaseAction {
    if hard_mute || !wake_word_always_on || !speech_pack_ready {
        return VoiceReleaseAction::EndSession;
    }
    if voice_mode && persistent_mic && is_dictating {
        VoiceReleaseAction::KeepWarmStandby {
            notify_worker: !worker_already_waiting,
        }
    } else {
        VoiceReleaseAction::StartBackgroundStandby
    }
}

impl AppController {
    pub fn speech_voice(&self) -> String {
        let choice = self
            .settings
            .get_string(gestu_storage::settings::KEY_TTS_VOICE);
        if let Some(ref raw) = choice {
            if let Some(sel) = catalog::parse_selection(raw) {
                if store::is_installed(&self.data_dir, sel.voice) {
                    return raw.clone();
                }
                if self.speech_pack.ready.load(Ordering::Acquire) {
                    return JENNY_LABEL.to_owned();
                }
                return String::new();
            }
            return raw.clone();
        }
        if self.speech_pack.ready.load(Ordering::Acquire) {
            JENNY_LABEL.to_owned()
        } else {
            String::new()
        }
    }

    pub fn is_sherpa_voice_locked(&self, voice_id: &str) -> bool {
        voice_id != catalog::FREE_VOICE_ID
            && self.is_feature_locked(gestu_llm::pro::ProFeature::PremiumVoices)
    }

    /// Returns the active Sherpa-ONNX catalog voice + speaker if the user currently selected
    /// an installed neural voice (including legacy `"Jenny · Sherpa-ONNX"`).
    /// Premium voices fall back to Jenny when [`ProFeature::PremiumVoices`] is locked.
    pub fn active_sherpa_selection(&self) -> Option<catalog::SherpaSelection> {
        let raw = self.speech_voice();
        let sel = catalog::parse_selection(&raw)?;
        if self.is_sherpa_voice_locked(sel.voice.id) {
            let jenny = catalog::by_id(catalog::FREE_VOICE_ID)?;
            return store::is_installed(&self.data_dir, jenny).then_some(
                catalog::SherpaSelection {
                    voice: jenny,
                    speaker_index: 0,
                },
            );
        }
        store::is_installed(&self.data_dir, sel.voice).then_some(sel)
    }

    /// Returns the per-voice Sherpa-ONNX sampling adjustments (`noise_scale`, `noise_scale_w`,
    /// `silence_scale`), falling back to that voice model's published defaults.
    pub fn sherpa_tuning(&self, voice_id: &str) -> catalog::SherpaTuning {
        let fallback = catalog::by_id(voice_id)
            .map(|v| v.default_tuning)
            .unwrap_or_default();
        let raw = self.settings.sherpa_tuning_raw(voice_id);
        catalog::SherpaTuning::parse(raw.as_deref(), fallback)
    }

    pub fn set_sherpa_tuning(&self, voice_id: &str, tuning: catalog::SherpaTuning) {
        self.settings
            .set_sherpa_tuning_raw(voice_id, &tuning.clamped().encoded());
    }

    pub fn reset_sherpa_tuning(&self, voice_id: &str) {
        self.settings.clear_sherpa_tuning(voice_id);
        self.settings.set_tts_speed(1.0);
    }

    pub fn select_sherpa_voice(&self, voice_id: &str, speaker_index: usize) {
        let Some(voice) = catalog::by_id(voice_id) else {
            return;
        };
        if self.is_sherpa_voice_locked(voice.id) {
            self.notify_feature_locked(gestu_llm::pro::ProFeature::PremiumVoices);
            return;
        }
        self.end_voice_session();
        if voice.id == catalog::FREE_VOICE_ID && speaker_index == 0 {
            self.settings.set_tts_voice(JENNY_LABEL);
        } else {
            self.settings
                .set_tts_voice(&voice.storage_key(speaker_index));
        }
    }

    /// Builds the full synthesis request for the active Sherpa-ONNX voice (if selected & installed).
    pub fn active_sherpa_request(&self) -> Option<gestu_win::tts::SherpaSpeakRequest> {
        let sel = self.active_sherpa_selection()?;
        let tuning = self.sherpa_tuning(sel.voice.id);
        Some(gestu_win::tts::SherpaSpeakRequest {
            data_dir: self.data_dir.clone(),
            selection_key: sel.selection_key(),
            speed: self.settings.tts_speed(),
            noise_scale: tuning.noise_scale,
            noise_scale_w: tuning.noise_scale_w,
            silence_scale: tuning.silence_scale,
        })
    }

    /// Returns the Sherpa-ONNX ASR pack directory when the speech pack is installed.
    pub fn speech_model(&self) -> Option<PathBuf> {
        self.speech_pack
            .ready
            .load(Ordering::Acquire)
            .then(|| pack::location(&self.data_dir))
    }

    /// Returns the active offline Sherpa-ONNX ASR model (selected by the user if installed,
    /// otherwise falling back to built-in Whisper Base English).
    pub fn active_asr_model(&self) -> &'static asr_catalog::SherpaAsrModel {
        let wanted = self.settings.stt_asr_model();
        asr_catalog::resolve_installed(&self.data_dir, &wanted)
            .unwrap_or_else(asr_catalog::default_model)
    }

    /// Builds the full Sherpa-ONNX speech-recognition config (microphone, ASR model, pause timeout)
    /// whenever the local speech pack is installed — independent of whether a Sherpa or Windows
    /// TTS output voice is currently active.
    pub fn sherpa_listen_config(&self) -> Option<gestu_win::stt::SherpaListenConfig> {
        let pack_root = self.speech_model()?;
        let device = self.settings.stt_input_device();
        let device_name = (!device.trim().is_empty()).then_some(device);
        let asr_model_id = self.active_asr_model().id.to_string();
        Some(gestu_win::stt::SherpaListenConfig {
            pack_root,
            device_name,
            asr_model_id,
            pause_timeout_secs: self.settings.pause_for_mode(self.voice_mode()),
        })
    }

    /// Enumerates Windows microphone input devices on a background blocking thread so the UI
    /// thread never stalls inside WASAPI/cpal device queries.
    pub fn refresh_input_devices(self: &Arc<Self>) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let res = tokio::task::spawn_blocking(|| {
                (
                    audio::list_input_devices(),
                    audio::default_input_device_name(),
                )
            })
            .await;
            if let Ok((devices, default_dev)) = res {
                *write_recover(&this.speech_pack.input_devices) = devices;
                *write_recover(&this.speech_pack.default_input_device) = default_dev;
                let _ = this.ui_tx.send(UiNotification::Refresh);
            }
        });
    }

    pub fn select_asr_model(&self, model_id: &str) {
        let Some(model) = asr_catalog::by_id(model_id) else {
            return;
        };
        if !asr_catalog::is_installed(&self.data_dir, model) {
            return;
        }
        self.end_voice_session();
        self.settings.set_stt_asr_model(model.id);
        let _ = self.ui_tx.send(UiNotification::StatusMessage(format!(
            "Speech recognition set to {}.",
            model.display_name
        )));
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn download_asr_model(self: &Arc<Self>, model_id: &'static str) {
        let Some(model) = asr_catalog::by_id(model_id) else {
            return;
        };
        if self.settings.total_privacy_mode() {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Total Privacy blocks downloads. Turn it off temporarily to download speech recognition models."
                    .into(),
            ));
            return;
        }
        {
            let mut active = write_recover(&self.speech_pack.downloading_asr_id);
            if active.is_some() {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(
                    "Another speech recognition model download is already in progress.".into(),
                ));
                return;
            }
            *active = Some(model.id.to_string());
        }
        self.speech_pack.asr_cancel.store(false, Ordering::Release);
        self.speech_pack.asr_percent.store(0, Ordering::Release);
        let _ = self.ui_tx.send(UiNotification::Refresh);

        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let result = asr_catalog::download_model(
                this.data_dir.clone(),
                model,
                |pct| {
                    this.speech_pack.asr_percent.store(pct, Ordering::Release);
                    let _ = this.ui_tx.send(UiNotification::Refresh);
                },
                || {
                    this.speech_pack.asr_cancel.load(Ordering::Acquire)
                        || this.settings.total_privacy_mode()
                },
            )
            .await;

            let msg = match result {
                Ok(()) => {
                    this.settings.set_stt_asr_model(model.id);
                    format!(
                        "{} is installed and active for voice input.",
                        model.display_name
                    )
                }
                Err(e) => e,
            };
            *write_recover(&this.speech_pack.downloading_asr_id) = None;
            this.speech_pack.asr_percent.store(0, Ordering::Release);
            let _ = this.ui_tx.send(UiNotification::StatusMessage(msg));
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn cancel_asr_download(&self) {
        self.speech_pack.asr_cancel.store(true, Ordering::Release);
    }

    pub fn delete_asr_model(&self, model_id: &str) {
        let Some(model) = asr_catalog::by_id(model_id) else {
            return;
        };
        if self.settings.stt_asr_model() == model.id {
            self.end_voice_session();
            self.settings
                .set_stt_asr_model(asr_catalog::DEFAULT_ASR_MODEL_ID);
        }
        match asr_catalog::delete_model(&self.data_dir, model) {
            Ok(()) => {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(format!(
                    "Removed {} files.",
                    model.display_name
                )));
            }
            Err(e) => {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(e));
            }
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Downloads any voice from the pinned Sherpa-ONNX catalog into `<data_dir>/speech/voices/`.
    pub fn download_sherpa_voice(self: &Arc<Self>, voice_id: &'static str) {
        let Some(voice) = catalog::by_id(voice_id) else {
            return;
        };
        if self.is_sherpa_voice_locked(voice.id) {
            self.notify_feature_locked(gestu_llm::pro::ProFeature::PremiumVoices);
            return;
        }
        if self.settings.total_privacy_mode() {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Total Privacy blocks downloads. Turn it off temporarily to download voices."
                    .into(),
            ));
            return;
        }
        {
            let mut active = write_recover(&self.speech_pack.downloading_voice_id);
            if active.is_some() {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(
                    "Another voice download is already in progress.".into(),
                ));
                return;
            }
            *active = Some(voice.id.to_string());
        }
        self.speech_pack
            .voice_cancel
            .store(false, Ordering::Release);
        self.speech_pack.voice_percent.store(0, Ordering::Release);
        let _ = self.ui_tx.send(UiNotification::Refresh);

        let this = self.clone();
        self.runtime.spawn(async move {
            let result = store::download_voice(
                this.data_dir.clone(),
                voice,
                |pct| {
                    this.speech_pack.voice_percent.store(pct, Ordering::Release);
                    let _ = this.ui_tx.send(UiNotification::Refresh);
                },
                || {
                    this.speech_pack.voice_cancel.load(Ordering::Acquire)
                        || this.settings.total_privacy_mode()
                },
            )
            .await;

            let msg = match result {
                Ok(()) => format!("{} voice is ready to use.", voice.display_name),
                Err(e) => e,
            };
            *write_recover(&this.speech_pack.downloading_voice_id) = None;
            this.speech_pack.voice_percent.store(0, Ordering::Release);
            let _ = this.ui_tx.send(UiNotification::StatusMessage(msg));
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn cancel_sherpa_voice_download(&self) {
        self.speech_pack.voice_cancel.store(true, Ordering::Release);
    }

    pub fn delete_sherpa_voice(&self, voice_id: &str) {
        let Some(voice) = catalog::by_id(voice_id) else {
            return;
        };
        if self
            .active_sherpa_selection()
            .is_some_and(|sel| sel.voice.id == voice.id)
        {
            self.end_voice_session();
            if self.speech_pack.ready.load(Ordering::Acquire) && voice.id != catalog::FREE_VOICE_ID
            {
                self.settings.set_tts_voice(JENNY_LABEL);
            } else {
                self.settings.set_tts_voice("");
            }
        }
        match store::delete_voice(&self.data_dir, voice) {
            Ok(()) => {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(format!(
                    "Removed {} voice files.",
                    voice.display_name
                )));
            }
            Err(e) => {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(e));
            }
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Previews a specific installed Sherpa-ONNX voice + speaker using its saved tuning & speed.
    pub fn preview_sherpa_voice(&self, voice_id: &str, speaker_index: usize) {
        if self.voice_mode() || self.is_dictating.load(Ordering::SeqCst) {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "End the microphone session before testing a voice.".into(),
            ));
            return;
        }
        let Some(voice) = catalog::by_id(voice_id) else {
            return;
        };
        if !store::is_installed(&self.data_dir, voice) {
            return;
        }
        let sid = voice.clamp_speaker(speaker_index);
        let tuning = self.sherpa_tuning(voice.id);
        let req = gestu_win::tts::SherpaSpeakRequest {
            data_dir: self.data_dir.clone(),
            selection_key: voice.selection_key(sid),
            speed: self.settings.tts_speed(),
            noise_scale: tuning.noise_scale,
            noise_scale_w: tuning.noise_scale_w,
            silence_scale: tuning.silence_scale,
        };
        let speaker_lbl = if voice.is_multi_speaker() {
            format!("{} ({})", voice.display_name, voice.speaker_name(sid))
        } else {
            voice.display_name.to_string()
        };
        let sample =
            format!("Hello, I'm {speaker_lbl}. What are your top three priorities for today?");
        let tts = self.tts.clone();
        let ui_tx = self.ui_tx.clone();
        self.runtime.spawn(async move {
            if let Err(err) = tts.speak_with_sherpa(&sample, &req).await {
                let _ = ui_tx.send(UiNotification::StatusMessage(format!(
                    "Voice preview failed: {err}"
                )));
            }
            let _ = ui_tx.send(UiNotification::Refresh);
        });
    }

    /// Cuts off Jenny immediately (mid-sentence if speaking) and re-opens the microphone right
    /// away so the user can give their next command or steer an active agent turn seamlessly.
    pub fn interrupt_and_listen(self: &Arc<Self>) {
        gestu_llm::control::interrupt();
        self.cancel_playback();
        write_recover(&self.voice_live_status).clear();
        if !self.voice_mode() {
            return;
        }
        self.capture.waiting.store(false, Ordering::SeqCst);
        self.capture.processing.store(false, Ordering::SeqCst);
        self.capture.turn_dispatched.store(false, Ordering::SeqCst);
        self.capture.hearing_user.store(false, Ordering::SeqCst);
        self.capture.ready.store(
            std::env::var("GESTU_FAKE_STT").as_deref() == Ok("1"),
            Ordering::SeqCst,
        );
        self.capture.barge_in.store(true, Ordering::SeqCst);
        if self.capture.persistent_mic.load(Ordering::SeqCst)
            && self.is_dictating.load(Ordering::SeqCst)
        {
            if !self.stt.resume_turn() && std::env::var("GESTU_FAKE_STT").as_deref() != Ok("1") {
                self.capture.barge_in.store(false, Ordering::SeqCst);
                self.toggle_dictation();
            }
        } else if !self.is_dictating.load(Ordering::SeqCst) {
            self.toggle_dictation();
        }
        *write_recover(&self.dictation_partial) = "Listening for your next command…".into();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn install_speech_pack(self: &Arc<Self>) {
        if self.settings.total_privacy_mode() {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Total Privacy blocks downloads. You can use a local copy of the Jenny pack."
                    .into(),
            ));
            return;
        }
        if self.speech_pack.installing.swap(true, Ordering::AcqRel) {
            return;
        }
        self.speech_pack.cancel.store(false, Ordering::Release);
        self.speech_pack.percent.store(0, Ordering::Release);
        let this = self.clone();
        self.runtime.spawn(async move {
            let result = pack::install(
                this.data_dir.join(pack::PACK),
                |percent| {
                    this.speech_pack.percent.store(percent, Ordering::Release);
                    let _ = this.ui_tx.send(UiNotification::Refresh);
                },
                || {
                    this.speech_pack.cancel.load(Ordering::Acquire)
                        || this.settings.total_privacy_mode()
                },
            )
            .await;
            let message = match result {
                Ok(()) => {
                    this.speech_pack.ready.store(true, Ordering::Release);
                    this.settings.set_tts_voice(JENNY_LABEL);
                    "Jenny and English speech recognition are ready. Press F9 to start voice chat."
                        .into()
                }
                Err(e) => e,
            };
            this.speech_pack.installing.store(false, Ordering::Release);
            let _ = this.ui_tx.send(UiNotification::StatusMessage(message));
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn end_voice_session(&self) {
        self.voice_mode.store(false, Ordering::SeqCst);
        self.dictation_generation.fetch_add(1, Ordering::SeqCst);
        self.capture.reset();
        self.is_dictating.store(false, Ordering::SeqCst);
        self.stt.stop();
        self.cancel_playback();
        write_recover(&self.voice_live_status).clear();
        write_recover(&self.dictation_partial).clear();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn voice_mode(&self) -> bool {
        self.voice_mode.load(Ordering::SeqCst)
    }

    fn can_listen_while_working(&self) -> bool {
        self.capture.listen_during_turn()
    }

    pub fn voice_phase(&self) -> VoicePhase {
        let speaking = read_recover(&self.is_speaking_msg_id).is_some();
        self.capture.phase(compute_voice_phase(
            self.voice_mode(),
            speaking,
            self.is_streaming.load(Ordering::SeqCst),
            self.is_dictating.load(Ordering::SeqCst),
        ))
    }

    /// Releases the active voice floor cleanly without killing always-on hotword standby.
    /// - Always stops active TTS playback and desktop control immediately.
    /// - When `!hard_mute` and `wake_word_always_on` is enabled with the speech pack installed,
    ///   transitions into hotword standby (`VoicePhase::Waiting`) — keeping a warm persistent
    ///   speech worker alive in `Mode::Waiting` with zero process-restart delay.
    /// - Otherwise ends the voice session and shuts down the microphone.
    pub fn release_voice_floor_or_end(self: &Arc<Self>, hard_mute: bool) {
        self.release_voice_floor_or_end_inner(hard_mute, false);
    }

    pub(crate) fn handle_stt_end(self: &Arc<Self>, hard_mute: bool) {
        // On a soft `SttEvent::End`, the Sherpa worker already moved itself into `Mode::Waiting`
        // before emitting `CONTROL:END`, so we keep it warm without sending a redundant `SLEEP`.
        self.release_voice_floor_or_end_inner(hard_mute, !hard_mute);
    }

    fn release_voice_floor_or_end_inner(
        self: &Arc<Self>,
        hard_mute: bool,
        worker_already_waiting: bool,
    ) {
        gestu_llm::control::interrupt();
        self.cancel_playback();
        write_recover(&self.voice_live_status).clear();
        write_recover(&self.dictation_partial).clear();

        let action = decide_voice_release_action(
            hard_mute,
            self.settings.wake_word_always_on(),
            self.speech_pack.ready.load(Ordering::Acquire),
            self.voice_mode(),
            self.capture.persistent_mic.load(Ordering::SeqCst),
            self.is_dictating.load(Ordering::SeqCst),
            worker_already_waiting,
        );
        match action {
            VoiceReleaseAction::EndSession => self.end_voice_session(),
            VoiceReleaseAction::KeepWarmStandby { notify_worker } => {
                self.capture.hands_free.store(true, Ordering::SeqCst);
                self.capture.enter_standby(true);
                let fake_stt = std::env::var("GESTU_FAKE_STT").as_deref() == Ok("1");
                if notify_worker && !fake_stt && !self.stt.enter_standby() {
                    self.start_background_wake_standby();
                    return;
                }
                let _ = self.ui_tx.send(UiNotification::Refresh);
            }
            VoiceReleaseAction::StartBackgroundStandby => {
                self.start_background_wake_standby();
            }
        }
    }

    /// Explicitly puts a persistent voice session into hotword standby ("go to sleep"), falling
    /// back to [`Self::release_voice_floor_or_end`] when no persistent worker is active.
    fn enter_voice_standby(self: &Arc<Self>) {
        gestu_llm::control::interrupt();
        self.cancel_playback();
        write_recover(&self.voice_live_status).clear();
        write_recover(&self.dictation_partial).clear();
        if self.voice_mode()
            && self.capture.persistent_mic.load(Ordering::SeqCst)
            && self.is_dictating.load(Ordering::SeqCst)
        {
            self.capture.hands_free.store(true, Ordering::SeqCst);
            self.capture.enter_standby(true);
            let fake_stt = std::env::var("GESTU_FAKE_STT").as_deref() == Ok("1");
            if !fake_stt && !self.stt.enter_standby() {
                self.release_voice_floor_or_end(false);
                return;
            }
            let _ = self.ui_tx.send(UiNotification::Refresh);
        } else {
            self.release_voice_floor_or_end(false);
        }
    }

    /// Starts or ends a voice conversation.
    /// - If currently in quiet wake-word standby (`waiting == true`), wakes immediately into active
    ///   Listening instead of killing the microphone.
    /// - When ending an active voice conversation with `wake_word_always_on` enabled, returns to
    ///   quiet hotword standby so hotwords keep working while the app is open.
    pub fn toggle_voice_mode(self: &Arc<Self>) {
        if self.voice_mode() {
            if self.capture.waiting.load(Ordering::SeqCst) {
                self.start_voice(false);
            } else {
                self.release_voice_floor_or_end(false);
            }
            return;
        }
        self.start_voice(false);
    }

    pub fn start_with_wake_word(self: &Arc<Self>) {
        if !self.speech_pack.ready.load(Ordering::Acquire) {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Install the Jenny pack in Voice & Audio to enable Hey Gestu.".into(),
            ));
            return;
        }
        self.start_voice(true);
    }

    /// Quietly arms local wake-word standby ("Hey Gestu", "Hey Agent", "Hey G", "One more thing")
    /// without navigating away from the user's current route or collapsing Home.
    pub fn start_background_wake_standby(self: &Arc<Self>) {
        self.start_background_wake_standby_inner(true);
    }

    fn start_background_wake_standby_inner(self: &Arc<Self>, reset_restarts: bool) {
        if !self.speech_pack.ready.load(Ordering::Acquire) {
            return;
        }
        if self.voice_mode()
            && self.capture.hands_free.load(Ordering::SeqCst)
            && self.capture.waiting.load(Ordering::SeqCst)
            && self.is_dictating.load(Ordering::SeqCst)
        {
            return;
        }
        if self.chat_setup_issue().is_some() {
            return;
        }
        self.end_voice_session();
        if reset_restarts {
            self.voice_silent_restarts.store(0, Ordering::SeqCst);
        }
        self.capture.hands_free.store(true, Ordering::SeqCst);
        self.capture.persistent_mic.store(true, Ordering::SeqCst);
        self.capture.waiting.store(true, Ordering::SeqCst);
        self.capture.barge_in.store(false, Ordering::SeqCst);
        self.voice_mode.store(true, Ordering::SeqCst);
        self.toggle_dictation();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    fn start_voice(self: &Arc<Self>, hands_free: bool) {
        // A dictation draft must never silently turn into a sent utterance.
        self.end_voice_session();
        self.home.expanded.store(false, Ordering::Relaxed);
        *write_recover(&self.active_route) = AppRoute::Chat;
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
        let persistent = hands_free || self.speech_pack.ready.load(Ordering::Acquire);
        self.capture.hands_free.store(hands_free, Ordering::SeqCst);
        self.capture
            .persistent_mic
            .store(persistent, Ordering::SeqCst);
        self.capture.waiting.store(hands_free, Ordering::SeqCst);
        self.capture.barge_in.store(false, Ordering::SeqCst);
        self.voice_mode.store(true, Ordering::SeqCst);
        // Even if an agent turn is ALREADY streaming when the user activates Voice Mode, arm the
        // persistent command mic so barge-in ("Hold on") and "Chill out" work immediately.
        if persistent && !self.is_dictating.load(Ordering::SeqCst) {
            if let Some(issue) = self.chat_setup_issue() {
                self.end_voice_session();
                let _ = self.ui_tx.send(UiNotification::StatusMessage(issue));
                return;
            }
            self.toggle_dictation();
        } else {
            self.resume_voice_listening();
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Reopen the conversation after audio ends, including a mid-turn progress update.
    pub fn hand_back_voice(self: &Arc<Self>) {
        if !self.voice_mode()
            || self.capture.waiting.load(Ordering::SeqCst)
            || read_recover(&self.is_speaking_msg_id).is_some()
            || self.capture.user_has_floor()
        {
            return;
        }
        self.capture
            .playback_finished(self.is_streaming.load(Ordering::SeqCst));
        self.resume_voice_listening();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn resume_voice_listening(self: &Arc<Self>) {
        if !self.voice_mode()
            || read_recover(&self.is_speaking_msg_id).is_some()
            || (self.is_streaming.load(Ordering::SeqCst) && !self.can_listen_while_working())
        {
            return;
        }
        if self.capture.persistent_mic.load(Ordering::SeqCst)
            && self.is_dictating.load(Ordering::SeqCst)
        {
            if self.capture.take_resume_needed() {
                if std::env::var("GESTU_FAKE_STT").as_deref() == Ok("1") {
                    self.capture.mark_ready(true);
                } else if !self.stt.resume_turn() {
                    self.end_voice_session();
                    let _ = self.ui_tx.send(UiNotification::StatusMessage(
                        "The voice microphone stopped. Start a new session.".into(),
                    ));
                }
            }
            return;
        }
        if !self.is_dictating.load(Ordering::SeqCst) {
            if let Some(issue) = self.chat_setup_issue() {
                self.end_voice_session();
                let _ = self.ui_tx.send(UiNotification::StatusMessage(issue));
                return;
            }
            self.toggle_dictation();
        }
    }

    /// A verified interruption with an attached question. The recognizer
    /// stays in command mode for the answer, avoiding a second mic reset.
    pub(crate) fn take_spoken_interruption(self: &Arc<Self>, text: &str) {
        if !self.voice_mode() || self.capture.waiting.load(Ordering::SeqCst) {
            return;
        }
        gestu_llm::control::interrupt();
        self.cancel_playback();
        self.capture.turn_dispatched.store(false, Ordering::SeqCst);
        self.voice_take_utterance(text);
    }

    /// A finished utterance during a conversation: stop listening (or switch persistent mic into
    /// barge-in command mode) and send it as the next turn (or mid-turn steering).
    /// Returns false when no conversation is on, so dictation fills the composer as usual.
    pub fn voice_take_utterance(self: &Arc<Self>, text: &str) -> bool {
        if !self.voice_mode() {
            return false;
        }
        self.capture.processing.store(false, Ordering::SeqCst);
        self.capture.hearing_user.store(false, Ordering::SeqCst);
        if matches!(
            text.trim()
                .trim_end_matches(['.', '!', '?'])
                .to_ascii_lowercase()
                .as_str(),
            "stop control" | "stop controlling" | "stop computer control" | "pause control"
        ) {
            gestu_llm::control::interrupt();
            self.capture.turn_dispatched.store(true, Ordering::SeqCst);
            self.hand_back_voice();
            return true;
        }
        if is_sleep_phrase(text) {
            self.enter_voice_standby();
            return true;
        }
        if is_end_phrase(text) {
            self.release_voice_floor_or_end(is_hard_mute_phrase(text));
            return true;
        }
        if is_narration_stop_phrase(text) {
            self.interrupt_and_listen();
            return true;
        }
        if let Some(rest) = narration_stop_remainder(text) {
            if rest.is_empty() {
                self.interrupt_and_listen();
            } else if is_sleep_phrase(rest) {
                self.enter_voice_standby();
            } else if is_end_phrase(rest) {
                self.release_voice_floor_or_end(is_hard_mute_phrase(rest));
            } else {
                self.take_spoken_interruption(rest);
            }
            return true;
        }
        if read_recover(&self.is_speaking_msg_id).is_some()
            && let Some(rest) = gestu_win::speech::interruption_remainder(text)
        {
            if rest.is_empty() {
                self.interrupt_and_listen();
            } else if is_sleep_phrase(rest) {
                self.enter_voice_standby();
            } else if is_end_phrase(rest) {
                self.release_voice_floor_or_end(is_hard_mute_phrase(rest));
            } else {
                self.take_spoken_interruption(rest);
            }
            return true;
        }
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
        self.capture.barge_in.store(false, Ordering::SeqCst);
        self.capture.between_updates.store(false, Ordering::SeqCst);
        if self.capture.persistent_mic.load(Ordering::SeqCst) {
            if !self.capture.try_claim_persistent_turn() {
                return true;
            }
            self.send_composer_message(text.to_string());
            // If send_composer_message returned without starting a turn (e.g. a synchronous
            // local slash command or setup guard), hand the floor back immediately.
            if !self.is_streaming.load(Ordering::SeqCst)
                && read_recover(&self.is_speaking_msg_id).is_none()
            {
                self.resume_voice_listening();
            }
            return true;
        }
        self.dictation_generation.fetch_add(1, Ordering::SeqCst);
        self.stt.stop();
        self.is_dictating.store(false, Ordering::SeqCst);
        *write_recover(&self.dictation_partial) = String::new();
        self.send_composer_message(text.to_string());
        true
    }

    /// Handles an STT failure cleanly so hands-free voice mode never stays stuck in a zombie state.
    pub(crate) fn handle_stt_error(&self, err: &str) {
        self.is_dictating.store(false, Ordering::SeqCst);
        *write_recover(&self.dictation_partial) = String::new();
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
        let was_voice = self.voice_mode.swap(false, Ordering::SeqCst);
        self.capture.reset();
        if was_voice {
            self.cancel_playback();
        }
        let msg = if was_voice {
            format!("Voice stopped: {err}")
        } else {
            format!("Dictation: {err}")
        };
        let _ = self.ui_tx.send(UiNotification::StatusMessage(msg));
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Handles an STT session stop. In non-persistent voice mode when idle, auto-restarts dictation
    /// with capped backoff (at most [`MAX_SILENT_VOICE_RESTARTS`] consecutive silent restarts).
    pub(crate) fn handle_stt_stopped(self: &Arc<Self>) {
        self.is_dictating.store(false, Ordering::SeqCst);
        *write_recover(&self.dictation_partial) = String::new();

        if self.capture.persistent_mic.load(Ordering::SeqCst) {
            let can_self_heal = self.settings.wake_word_always_on()
                && self.speech_pack.ready.load(Ordering::Acquire);
            if can_self_heal {
                let attempt = self.voice_silent_restarts.fetch_add(1, Ordering::SeqCst) + 1;
                self.end_voice_session();
                if let Some(delay) = silent_restart_backoff(attempt) {
                    let expected_gen = self.dictation_generation.load(Ordering::SeqCst);
                    let this = Arc::clone(self);
                    self.runtime.spawn(async move {
                        tokio::time::sleep(delay).await;
                        if this.dictation_generation.load(Ordering::SeqCst) == expected_gen
                            && this.settings.wake_word_always_on()
                            && this.speech_pack.ready.load(Ordering::Acquire)
                            && !this.voice_mode()
                            && !this.is_dictating.load(Ordering::SeqCst)
                        {
                            this.start_background_wake_standby_inner(false);
                        }
                    });
                    return;
                }
                self.voice_silent_restarts.store(0, Ordering::SeqCst);
            } else {
                self.end_voice_session();
            }
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Voice microphone disconnected.".into(),
            ));
            return;
        }
        let should_recover = self.voice_mode()
            && (!self.is_streaming.load(Ordering::SeqCst) || self.can_listen_while_working())
            && read_recover(&self.is_speaking_msg_id).is_none();

        if should_recover {
            let attempt = self.voice_silent_restarts.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(delay) = silent_restart_backoff(attempt) {
                let this = Arc::clone(self);
                self.runtime.spawn(async move {
                    tokio::time::sleep(delay).await;
                    if this.voice_mode()
                        && !this.is_dictating.load(Ordering::SeqCst)
                        && (!this.is_streaming.load(Ordering::SeqCst)
                            || this.can_listen_while_working())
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

    #[test]
    fn hands_free_phase_reports_readiness_sleep_barge_in_and_mic_off() {
        let capture = VoiceCapture::default();
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Starting);
        capture.waiting.store(true, Ordering::SeqCst);
        capture.ready.store(true, Ordering::SeqCst);
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Waiting);
        assert_eq!(capture.phase(VoicePhase::Off), VoicePhase::Off);
        capture.waiting.store(false, Ordering::SeqCst);
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Listening);
        capture.processing.store(true, Ordering::SeqCst);
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Processing);
        assert_eq!(capture.phase(VoicePhase::Speaking), VoicePhase::Speaking);
        // Barge-in overrides Thinking while streaming so the card flips back to Listening.
        capture.processing.store(false, Ordering::SeqCst);
        capture.barge_in.store(true, Ordering::SeqCst);
        assert_eq!(capture.phase(VoicePhase::Thinking), VoicePhase::Listening);
        capture.reset();
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Starting);
    }

    #[test]
    fn only_an_awake_tasks_reply_can_break_quiet_standby() {
        let capture = VoiceCapture::default();
        let session = capture.report_session();
        capture.enter_standby(false);
        assert!(capture.can_report(session));
        assert!(!capture.can_report(capture.report_session()));
        assert!(!capture.can_report(None));
        assert!(capture.waiting.load(Ordering::SeqCst));
        capture.enter_standby(true);
        assert!(!capture.can_report(session));
        capture.mark_ready(true);
        assert!(!capture.can_report(session));
        let next = capture.report_session();
        capture.reset();
        assert!(!capture.can_report(next));
    }

    #[test]
    fn processing_then_final_dispatches_utterance_and_resumes_cleanly() {
        let capture = VoiceCapture::default();
        capture.persistent_mic.store(true, Ordering::SeqCst);

        // Worker opens mic and reports READY.
        capture.mark_ready(false);
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Listening);

        // Pause detected: worker emits PROCESSING before running FinalRecognizer.
        capture.mark_processing();
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Processing);
        assert!(capture.processing.load(Ordering::SeqCst));
        assert!(!capture.turn_dispatched.load(Ordering::SeqCst));

        // Regression test: SttEvent::Final arriving right after SttEvent::Processing MUST claim
        // the turn and dispatch the utterance to the model (not get swallowed by `processing`).
        assert!(capture.try_claim_persistent_turn());
        assert!(!capture.processing.load(Ordering::SeqCst));
        assert!(capture.turn_dispatched.load(Ordering::SeqCst));
        assert!(!capture.ready.load(Ordering::SeqCst));

        // Duplicate/late FINAL before RESUME is deduplicated.
        assert!(!capture.try_claim_persistent_turn());

        // Turn + TTS finish: resume_voice_listening triggers RESUME to worker.
        assert!(capture.take_resume_needed());
        assert!(!capture.turn_dispatched.load(Ordering::SeqCst));
        assert!(!capture.take_resume_needed());

        // Worker acknowledges RESUME with CONTROL:AWAKE -> ready for next turn.
        capture.mark_ready(true);
        assert_eq!(capture.phase(VoicePhase::Listening), VoicePhase::Listening);
        capture.mark_processing();
        assert!(capture.try_claim_persistent_turn());

        // Standby/Waiting blocks accidental turn claims, but one-breath Awake + Final succeeds.
        capture.reset();
        capture.persistent_mic.store(true, Ordering::SeqCst);
        capture.waiting.store(true, Ordering::SeqCst);
        capture.ready.store(true, Ordering::SeqCst);
        assert!(!capture.try_claim_persistent_turn());
        assert!(!capture.take_resume_needed());
        capture.mark_ready(true);
        assert!(capture.try_claim_persistent_turn());
    }

    #[test]
    fn stop_and_chill_out_commands_end_session_without_false_positives() {
        assert!(is_end_phrase(" Stop listening! "));
        assert!(is_end_phrase("END VOICE CHAT."));
        assert!(is_end_phrase("Chill out!"));
        assert!(is_end_phrase("chill out, Gestu."));
        assert!(is_end_phrase("Okay, chill out please."));
        assert!(is_end_phrase("Chillout"));
        assert!(is_end_phrase("She'll out."));
        assert!(is_end_phrase("Enough!"));
        assert!(is_end_phrase("Okay, that's enough."));
        assert!(is_end_phrase("stop recording"));
        assert!(is_end_phrase("soft listening"));
        assert!(!is_end_phrase("Tell me when to stop listening."));
        assert!(!is_end_phrase("Let's chill out after we finish this game."));
        assert!(!is_end_phrase("Is that enough detail?"));
        assert!(!is_end_phrase("I had enough coffee."));
    }

    #[test]
    fn hard_mute_vs_soft_end_and_narration_stop_classification() {
        for phrase in [
            "Mute mic",
            "Mute the mic",
            "Mute microphone",
            "Turn off mic",
            "Alright, turn off the mic.",
            "Turn off voice",
            "Switch off voice",
            "Shut off voice",
        ] {
            assert!(is_hard_mute_phrase(phrase), "hard mute: {phrase}");
            assert!(is_end_phrase(phrase), "hard mute also ends: {phrase}");
        }
        for phrase in [
            "Chill out!",
            "Stop listening",
            "Stop recording",
            "That's enough",
            "All done",
            "I'm done",
            "Goodbye Gestu",
            "Stop voice",
        ] {
            assert!(is_end_phrase(phrase), "soft end: {phrase}");
            assert!(!is_hard_mute_phrase(phrase), "not hard mute: {phrase}");
        }
        for phrase in [
            "Stop dictating",
            "Stop dictating to me",
            "Stop dictation",
            "Stopped dictating",
            "Stop talking to me",
            "Stop speaking to me",
            "Stop reading to me",
            "Stop narrating",
            "Quit talking",
            "Stop talking please",
            "Stop dictating please",
            "Don't talk",
            "Dont talk",
            "Be quiet please",
            "Quiet down",
            "Shut up",
            "Okay, stop dictating please.",
        ] {
            assert!(
                is_narration_stop_phrase(phrase),
                "narration stop: {phrase}"
            );
            assert!(!is_end_phrase(phrase), "must not end session: {phrase}");
        }
        assert!(!is_narration_stop_phrase("Don't talk about politics."));
        assert_eq!(
            narration_stop_remainder("Stop dictating to me, check OBS"),
            Some("check OBS")
        );
        assert_eq!(
            narration_stop_remainder("Stop dictating, go to sleep."),
            Some("go to sleep.")
        );
        assert!(is_sleep_phrase("go to sleep."));
        assert_eq!(narration_stop_remainder("Stop dictating, please."), Some(""));
        assert_eq!(narration_stop_remainder("Don't talk about politics."), None);
    }

    #[test]
    fn release_voice_floor_preserves_hotword_standby_unless_disabled_or_hard_muted() {
        // Soft end with wake_word_always_on + live persistent worker keeps warm standby (0ms).
        assert_eq!(
            decide_voice_release_action(false, true, true, true, true, true, true),
            VoiceReleaseAction::KeepWarmStandby {
                notify_worker: false
            }
        );
        assert_eq!(
            decide_voice_release_action(false, true, true, true, true, true, false),
            VoiceReleaseAction::KeepWarmStandby {
                notify_worker: true
            }
        );
        // Soft end with wake_word_always_on + non-persistent/stopped mic starts background standby.
        assert_eq!(
            decide_voice_release_action(false, true, true, true, false, false, false),
            VoiceReleaseAction::StartBackgroundStandby
        );
        // Soft end when wake_word_always_on is OFF ends the voice session.
        assert_eq!(
            decide_voice_release_action(false, false, true, true, true, true, true),
            VoiceReleaseAction::EndSession
        );
        // Soft end when speech pack is not ready ends the voice session.
        assert_eq!(
            decide_voice_release_action(false, true, false, true, true, true, true),
            VoiceReleaseAction::EndSession
        );
        // Hard mic mute ALWAYS ends the voice session even when wake_word_always_on is ON.
        assert_eq!(
            decide_voice_release_action(true, true, true, true, true, true, false),
            VoiceReleaseAction::EndSession
        );
    }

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
        assert_eq!(
            compute_voice_phase(false, false, false, true),
            VoicePhase::Off
        );
        assert_eq!(
            compute_voice_phase(true, true, true, true),
            VoicePhase::Speaking
        );
        assert_eq!(
            compute_voice_phase(true, false, true, false),
            VoicePhase::Thinking
        );
        assert_eq!(
            compute_voice_phase(true, false, false, true),
            VoicePhase::Listening
        );
        assert_eq!(
            compute_voice_phase(true, false, false, false),
            VoicePhase::Off
        );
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

        let widget_only = make_msg(
            ChatRole::Assistant,
            vec![MessagePart::Text(
                "```gestu-widget\n<p>hello</p>\n```".into(),
            )],
            false,
        );
        assert_eq!(should_auto_speak_message(&widget_only, true, false), None);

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

        let note = make_msg(
            ChatRole::Assistant,
            vec![MessagePart::Text("Error: timeout".into())],
            true,
        );
        assert_eq!(should_auto_speak_message(&note, true, true), None);
        assert_eq!(should_auto_speak_message(&final_reply, false, false), None);
    }

    #[test]
    fn every_progress_update_hands_back_the_microphone_once() {
        let mic = VoiceCapture::default();
        mic.persistent_mic.store(true, Ordering::SeqCst);
        mic.mark_ready(false);
        assert!(mic.try_claim_persistent_turn());
        for _ in 0..3 {
            mic.playback_started();
            assert!(!mic.listen_during_turn());
            mic.playback_finished(true);
            assert!(mic.listen_during_turn());
            assert!(mic.take_resume_needed());
            assert!(!mic.take_resume_needed());
            mic.mark_ready(true);
            assert_eq!(mic.phase(VoicePhase::Thinking), VoicePhase::Listening);
        }
        mic.hearing_user.store(true, Ordering::SeqCst);
        assert!(mic.user_has_floor());
        mic.mark_processing();
        assert!(!mic.take_resume_needed());
        assert_eq!(mic.phase(VoicePhase::Thinking), VoicePhase::Processing);
        mic.hearing_user.store(false, Ordering::SeqCst);
        assert!(mic.try_claim_persistent_turn());
        assert!(!mic.try_claim_persistent_turn());
        mic.reset();
        mic.waiting.store(true, Ordering::SeqCst);
        mic.playback_finished(true);
        assert!(!mic.listen_during_turn());
        assert!(!mic.take_resume_needed());
    }

    #[test]
    fn playback_handoffs_survive_final_replacement_and_sleep() {
        let mic = VoiceCapture::default();
        mic.persistent_mic.store(true, Ordering::SeqCst);
        mic.mark_ready(false);
        mic.playback_started();
        mic.playback_started();
        mic.playback_finished(false);
        assert!(!mic.listen_during_turn());
        assert!(mic.take_resume_needed());
        assert!(!mic.take_resume_needed());
        mic.mark_ready(true);
        assert_eq!(mic.phase(VoicePhase::Listening), VoicePhase::Listening);
        mic.playback_started();
        mic.waiting.store(true, Ordering::SeqCst);
        mic.playback_finished(true);
        assert!(!mic.take_resume_needed());
        mic.reset();
        assert!(!mic.take_resume_needed());
        assert!(!mic.listen_during_turn());
    }

    #[test]
    fn humanize_tool_name_covers_desktop_and_clipboard_tools() {
        assert_eq!(
            humanize_tool_name("desktop_list_windows"),
            "checking open windows"
        );
        assert_eq!(humanize_tool_name("desktop_window"), "managing a window");
        assert_eq!(humanize_tool_name("desktop_launch_app"), "opening an app");
        assert_eq!(
            humanize_tool_name("desktop_clipboard_read"),
            "reading the clipboard"
        );
        assert_eq!(
            humanize_tool_name("desktop_clipboard_write"),
            "copying to the clipboard"
        );
        assert_eq!(humanize_tool_name("desktop_scroll"), "scrolling the window");
        assert_eq!(
            humanize_tool_name("desktop_ui_action"),
            "interacting with a control"
        );
        assert_eq!(
            humanize_tool_name("desktop_active_window"),
            "checking the active window"
        );
    }
}
