//! Full-duplex conversational voice agent & hands-free voice loop:
//! - Listen, send what was said (or steer an active turn mid-flight), narrate flowing thoughts
//!   and tool actions live using the fastest available backend (preferring an already-loaded
//!   idle local GPU model for sub-second updates), read final replies smoothly, and support
//!   instant voice barge-in ("Hold on", "Hey Gestu", "Stop talking") plus "Chill out" to stop.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use gestu_llm::catalog::service_by_id;
use gestu_llm::engine::{ProviderCandidate, TurnOptions, TurnParams};
use gestu_llm::local_llama::LocalEngineState;
use gestu_llm::stream::ServiceCredentials;
use gestu_storage::models::{ChatMessage, ChatRole, MessagePart};
use gestu_win::speech::{JENNY_LABEL, asr_catalog, audio, catalog, pack, store};

use crate::state::{AppController, AppRoute, UiNotification};
use crate::turn_runtime::{read_recover, write_recover};

/// Prefix used in `is_speaking_msg_id` while speaking a mid-turn live thought/progress update
/// (so final replies and barge-in can cleanly supersede it, and the Voice Card shows "Narrating").
pub const LIVE_PROGRESS_SPEECH_PREFIX: &str = "live-progress-";

/// Base speech formatting rules shared by the conversational voice narrator when rewriting final
/// replies into smooth spoken English for Sherpa-ONNX / Windows TTS.
pub const VOICE_NARRATOR_RULES: &str = "\
You are speaking aloud to the user through their active Gestu chat window. \
Rewrite the assistant's reply into smooth, friendly, natural spoken English meant to be heard, not read.\n\
Rules:\n\
- Speak in 2 to 5 concise, natural conversational sentences (or slightly more only when there are several distinct crucial facts).\n\
- Use warm, natural phrasing and contractions; keep full awareness of the user's current task.\n\
- Never use bullet points, numbered lists, markdown formatting, tables, em dashes, tildes, brackets, file paths, URLs, or raw code syntax.\n\
- Summarize code, tables, and numbers naturally (for example, say 'about three cents' instead of '~$0.027', and explain what changed instead of reading symbols).\n\
- Preserve every concrete result, caveat, or question the user needs to hear.\n\
- Output ONLY the spoken prose, with no preamble like 'Here is the summary'.";

/// Rules for mid-turn live narration while the main model is thinking or executing multi-step tools.
pub const LIVE_THOUGHT_NARRATOR_RULES: &str = "\
You are the live voice co-pilot narrating what the assistant is actively thinking and doing right now.\n\
Rules:\n\
- Give a crisp, friendly 1 to 2 sentence spoken status update (under 28 words).\n\
- Stay grounded in the user's current task and advance the story — NEVER repeat what you already told the user.\n\
- Translate tool actions into natural plain English (for example, say 'checking the screen', 'placing the bet', or 'scanning the files' instead of tool names like browser_screenshot or fs_read).\n\
- No markdown, no bullets, no paths, no URLs, no symbols, and no preamble.\n\
- Output ONLY the spoken sentence(s).";

/// Builds the full narrator system prompt combining the user's friendly voice persona, live task
/// context, recent spoken narration (to avoid repeating itself), and speech formatting rules.
pub fn build_voice_narrator_system_prompt(
    persona: &str,
    task_context: Option<&str>,
    prior_spoken: Option<&str>,
    live_progress: bool,
) -> String {
    let mut prompt = String::new();
    let trimmed_persona = persona.trim();
    if !trimmed_persona.is_empty() {
        prompt.push_str(trimmed_persona);
        prompt.push_str("\n\n");
    }
    prompt.push_str(if live_progress {
        LIVE_THOUGHT_NARRATOR_RULES
    } else {
        VOICE_NARRATOR_RULES
    });
    if let Some(goal) = task_context.map(str::trim).filter(|s| !s.is_empty()) {
        let clipped: String = goal.chars().take(420).collect();
        prompt.push_str("\n\nCurrent user task context:\n");
        prompt.push_str(&clipped);
    }
    if let Some(prev) = prior_spoken.map(str::trim).filter(|s| !s.is_empty()) {
        let clipped: String = prev.chars().take(240).collect();
        prompt.push_str("\n\nWhat you already told the user (do not repeat this):\n");
        prompt.push_str(&clipped);
    }
    prompt
}

/// Returns `true` when `raw_text` contains dense formatting (fenced code blocks, markdown tables,
/// multi-item bullet/numbered lists, or heavy code/path/symbol markup) that benefits from a fast
/// conversational voice rewrite before TTS synthesis. Short plain-English replies return `false`
/// so they speak immediately with zero added LLM latency.
pub fn needs_voice_agent_rewrite(raw_text: &str) -> bool {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("```") || trimmed.contains("~~~") {
        return true;
    }
    let mut bullet_lines = 0usize;
    let mut heading_lines = 0usize;
    let mut table_lines = 0usize;
    for line in trimmed.lines() {
        let t = line.trim();
        if t.starts_with("- ")
            || t.starts_with("* ")
            || t.starts_with("+ ")
            || t.starts_with("• ")
            || (t.len() >= 3
                && t.chars().next().is_some_and(|c| c.is_ascii_digit())
                && (t[1..].starts_with(". ") || t[1..].starts_with(") ")))
        {
            bullet_lines += 1;
        }
        if t.starts_with('#') {
            heading_lines += 1;
        }
        if t.starts_with('|') && t.ends_with('|') && t.matches('|').count() >= 2 {
            table_lines += 1;
        }
    }
    if table_lines >= 2 || bullet_lines >= 3 || (heading_lines >= 1 && bullet_lines >= 2) {
        return true;
    }
    let backticks = trimmed.matches('`').count();
    let choppy_symbols = trimmed.matches('—').count()
        + trimmed.matches('~').count()
        + trimmed.matches("->").count()
        + trimmed.matches('→').count()
        + trimmed.matches("::").count();
    (trimmed.len() >= 300 && (backticks >= 4 || choppy_symbols >= 2 || bullet_lines >= 2))
        || trimmed.len() >= 650
}

/// Converts internal tool identifiers into friendly, natural spoken verbs for fallback narration
/// and live Voice Card status labels.
pub fn humanize_tool_name(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    let friendly = match lower.as_str() {
        "browser_screenshot" => "checking the browser screen",
        "browser_snapshot" => "reading the page layout",
        "browser_click" => "clicking on the page",
        "browser_type" => "typing into the browser",
        "browser_scroll" => "scrolling the page",
        "browser_navigate" => "opening a web page",
        "browser_eval" => "inspecting the page",
        "desktop_screenshot" => "checking the screen",
        "desktop_ui_tree" => "inspecting the window",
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

/// One batch of recent streaming thoughts, intermediate commentary, and tool actions ready to be
/// summarized into a brief spoken progress update.
#[derive(Debug, Clone)]
pub struct LiveProgressBatch {
    pub reasoning_excerpt: String,
    pub commentary: String,
    pub tools: Vec<String>,
    pub prior_spoken: String,
}

/// Accumulates streaming thoughts (`ReasoningDelta`), tool activity, and intermediate commentary
/// during an active turn and emits paced batches so the user hears natural progress summaries
/// instead of staring at a frozen "Composing reply..." indicator.
#[derive(Debug, Clone)]
pub struct LiveThoughtAccumulator {
    turn_started: Instant,
    last_emitted: Option<Instant>,
    updates_emitted: usize,
    reasoning_buf: String,
    commentary_buf: String,
    tools_buf: Vec<String>,
    thought_breaks: usize,
    recent_spoken: VecDeque<String>,
}

impl LiveThoughtAccumulator {
    pub fn new(now: Instant) -> Self {
        Self {
            turn_started: now,
            last_emitted: None,
            updates_emitted: 0,
            reasoning_buf: String::new(),
            commentary_buf: String::new(),
            tools_buf: Vec::new(),
            thought_breaks: 0,
            recent_spoken: VecDeque::with_capacity(3),
        }
    }

    pub fn push_reasoning(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let had_trailing_nl = self.reasoning_buf.ends_with('\n');
        self.reasoning_buf.push_str(delta);
        self.thought_breaks += delta.matches("\n\n").count();
        if had_trailing_nl && delta.starts_with('\n') {
            self.thought_breaks += 1;
        }
        // Keep the newest ~2,400 chars so the fast narrator stays sub-second.
        if self.reasoning_buf.len() > 2_800 {
            let cut = self.reasoning_buf.len() - 2_400;
            let safe = self
                .reasoning_buf
                .char_indices()
                .find(|(i, _)| *i >= cut)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.reasoning_buf.drain(..safe);
        }
    }

    pub fn push_tool(&mut self, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() && self.tools_buf.len() < 12 {
            self.tools_buf.push(trimmed.to_string());
        }
    }

    pub fn push_intermediate_commentary(&mut self, text: &str) {
        let clean = text.trim();
        if clean.is_empty() {
            return;
        }
        if !self.commentary_buf.is_empty() {
            self.commentary_buf.push(' ');
        }
        self.commentary_buf.push_str(clean);
        if self.commentary_buf.len() > 900 {
            let cut = self.commentary_buf.len() - 800;
            let safe = self
                .commentary_buf
                .char_indices()
                .find(|(i, _)| *i >= cut)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.commentary_buf.drain(..safe);
        }
    }

    pub fn clear_pending(&mut self) {
        self.reasoning_buf.clear();
        self.commentary_buf.clear();
        self.tools_buf.clear();
        self.thought_breaks = 0;
    }

    pub fn record_spoken(&mut self, spoken: &str) {
        let clean = spoken.trim();
        if clean.is_empty() {
            return;
        }
        if self.recent_spoken.len() >= 3 {
            self.recent_spoken.pop_front();
        }
        self.recent_spoken.push_back(clean.to_string());
    }

    pub fn should_emit(&self, now: Instant) -> bool {
        let min_gap = if self.updates_emitted == 0 {
            Duration::from_millis(3_500)
        } else {
            Duration::from_millis(7_000)
        };
        let elapsed = match self.last_emitted {
            Some(prev) => now.saturating_duration_since(prev),
            None => now.saturating_duration_since(self.turn_started),
        };
        if elapsed < min_gap {
            return false;
        }
        let has_commentary = self.commentary_buf.trim().len() >= 24;
        let has_enough_thoughts = self.reasoning_buf.trim().len() >= 220
            || (self.thought_breaks >= 2 && self.reasoning_buf.trim().len() >= 110);
        let has_tool_progress = self.tools_buf.len() >= 2
            || (!self.tools_buf.is_empty() && self.reasoning_buf.trim().len() >= 90);
        has_commentary || has_enough_thoughts || has_tool_progress
    }

    pub fn take_batch(&mut self, now: Instant) -> Option<LiveProgressBatch> {
        if !self.should_emit(now) {
            return None;
        }
        self.last_emitted = Some(now);
        self.updates_emitted += 1;
        let prior_spoken = self
            .recent_spoken
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let batch = LiveProgressBatch {
            reasoning_excerpt: std::mem::take(&mut self.reasoning_buf),
            commentary: std::mem::take(&mut self.commentary_buf),
            tools: std::mem::take(&mut self.tools_buf),
            prior_spoken,
        };
        self.thought_breaks = 0;
        Some(batch)
    }
}

/// Fast deterministic fallback summarizer when no idle fast LLM is available (for example,
/// when the single-slot local model is busy generating the active turn itself).
pub fn summarize_live_thought_fallback(batch: &LiveProgressBatch) -> String {
    if !batch.commentary.trim().is_empty() {
        let clean = gestu_win::tts::prepare_conversational_speech(&batch.commentary);
        if clean.len() >= 10 {
            return clip_spoken_sentences(&clean, 2, 200);
        }
    }
    // Extract the newest substantive sentence(s) from the flowing reasoning stream.
    let cleaned_reasoning = gestu_win::tts::prepare_conversational_speech(&batch.reasoning_excerpt);
    let sentences: Vec<&str> = cleaned_reasoning
        .split(['.', '!', '?'])
        .map(str::trim)
        .filter(|s| s.len() >= 18 && !s.eq_ignore_ascii_case("okay") && !s.eq_ignore_ascii_case("let me see"))
        .collect();
    if let Some(last) = sentences.last() {
        let chosen = if sentences.len() >= 2 && last.len() < 70 {
            format!("{}. {}.", sentences[sentences.len() - 2], last)
        } else {
            format!("{last}.")
        };
        return clip_spoken_sentences(&chosen, 2, 200);
    }
    if !batch.tools.is_empty() {
        let mut uniq: Vec<String> = Vec::new();
        for t in &batch.tools {
            let h = humanize_tool_name(t);
            if !uniq.contains(&h) {
                uniq.push(h);
            }
        }
        return match uniq.as_slice() {
            [one] => format!("Still working on this, currently {one}."),
            [a, b, ..] => format!("Making progress, {a} and {b}."),
            _ => String::new(),
        };
    }
    String::new()
}

fn clip_spoken_sentences(text: &str, max_sentences: usize, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for part in text.split_inclusive(['.', '!', '?']) {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() && (count >= max_sentences || out.len() + t.len() + 1 > max_chars) {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
        count += 1;
    }
    if out.is_empty() {
        text.chars().take(max_chars).collect()
    } else {
        out
    }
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
    /// True after a barge-in interrupt while an agent turn is still running so the mic listens
    /// immediately for the user's next / steering command.
    pub barge_in: AtomicBool,
}

impl VoiceCapture {
    pub fn reset(&self) {
        self.ready.store(false, Ordering::SeqCst);
        self.processing.store(false, Ordering::SeqCst);
        self.turn_dispatched.store(false, Ordering::SeqCst);
        self.waiting.store(false, Ordering::SeqCst);
        self.hands_free.store(false, Ordering::SeqCst);
        self.persistent_mic.store(false, Ordering::SeqCst);
        self.barge_in.store(false, Ordering::SeqCst);
    }

    /// Updates state when the speech worker emits `READY` or `CONTROL:AWAKE`.
    pub fn mark_ready(&self, awake: bool) {
        if awake {
            self.waiting.store(false, Ordering::SeqCst);
        }
        self.ready.store(true, Ordering::SeqCst);
        self.processing.store(false, Ordering::SeqCst);
        self.turn_dispatched.store(false, Ordering::SeqCst);
    }

    /// Updates state when the speech worker begins offline final transcription (`PROCESSING`).
    pub fn mark_processing(&self) {
        self.ready.store(false, Ordering::SeqCst);
        self.processing.store(true, Ordering::SeqCst);
    }

    /// Claims a `FINAL:` utterance in persistent-mic mode. Always clears the visual `processing`
    /// flag and returns `true` iff this utterance should be dispatched to the active model.
    pub fn try_claim_persistent_turn(&self) -> bool {
        self.processing.store(false, Ordering::SeqCst);
        if self.waiting.load(Ordering::SeqCst)
            || self.turn_dispatched.swap(true, Ordering::SeqCst)
        {
            return false;
        }
        self.ready.store(false, Ordering::SeqCst);
        true
    }

    /// Returns whether a persistent-mic worker currently in `Commands` mode should be resumed to
    /// `Listening`, atomically clearing `turn_dispatched` and `processing`.
    pub fn take_resume_needed(&self) -> bool {
        if self.waiting.load(Ordering::SeqCst) {
            return false;
        }
        let had_turn = self.turn_dispatched.swap(false, Ordering::SeqCst);
        let had_processing = self.processing.swap(false, Ordering::SeqCst);
        let had_barge_in = self.barge_in.load(Ordering::SeqCst);
        had_turn || had_processing || had_barge_in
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
        if self.barge_in.load(Ordering::SeqCst) && current == VoicePhase::Thinking {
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

pub fn is_end_phrase(text: &str) -> bool {
    let norm = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "chill out"
            | "chill"
            | "chill out gestu"
            | "chill out jenny"
            | "stop recording"
            | "mute mic"
            | "stop listening"
            | "stopped listening"
            | "end voice chat"
            | "end voice mode"
            | "goodbye gestu"
            | "stop voice chat"
            | "turn off voice"
    )
}

impl AppController {
    pub fn speech_voice(&self) -> String {
        let choice = self.settings.get_string(gestu_storage::settings::KEY_TTS_VOICE);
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

    /// Returns the active Sherpa-ONNX catalog voice + speaker if the user currently selected
    /// an installed neural voice (including legacy `"Jenny · Sherpa-ONNX"`).
    pub fn active_sherpa_selection(&self) -> Option<catalog::SherpaSelection> {
        let raw = self.speech_voice();
        let sel = catalog::parse_selection(&raw)?;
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
            pause_timeout_secs: self.settings.stt_pause_timeout(),
        })
    }

    /// Enumerates Windows microphone input devices on a background blocking thread so the UI
    /// thread never stalls inside WASAPI/cpal device queries.
    pub fn refresh_input_devices(self: &Arc<Self>) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let res = tokio::task::spawn_blocking(|| {
                (audio::list_input_devices(), audio::default_input_device_name())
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
                    format!("{} is installed and active for voice input.", model.display_name)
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
        self.speech_pack.voice_cancel.store(false, Ordering::Release);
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
            if self.speech_pack.ready.load(Ordering::Acquire)
                && voice.id != catalog::FREE_VOICE_ID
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
        let sample = format!(
            "Hello, I'm {speaker_lbl}. What are your top three priorities for today?"
        );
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

    /// Compact snapshot of the active conversation's current task/goal so the conversational voice
    /// narrator always speaks with awareness of what the user is working on.
    pub fn active_voice_task_context(&self) -> Option<String> {
        let msgs = read_recover(&self.chat_messages);
        let latest_user = msgs
            .iter()
            .rev()
            .find(|m| m.role == ChatRole::User && !m.text().trim().is_empty())
            .map(|m| m.text());
        latest_user.map(|u| u.trim().chars().take(420).collect())
    }

    /// Picks the fastest available, non-contending LLM candidate for voice narration:
    /// 1. If `allow_local` is true and a local GPU/CPU model is ALREADY loaded (`Ready`) and idle
    ///    (`!is_busy()`), reuse that warm local engine directly (0 MB extra VRAM, 0 reload,
    ///    ~55–70 tok/s, zero cloud cost).
    /// 2. Otherwise use the active cloud candidate with `thinking_effort = "off"` (never contends
    ///    with a busy single-slot local `llama-server`).
    pub fn voice_narrator_candidate(&self, allow_local: bool) -> Option<ProviderCandidate> {
        if allow_local && !self.local_llama.is_busy() {
            let snap = self.local_llama.status_snapshot();
            if snap.state == LocalEngineState::Ready {
                let model_id = snap
                    .active_model_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .or(snap.active_model_id.clone())
                    .unwrap_or_default();
                if !model_id.is_empty() {
                    return Some(ProviderCandidate {
                        instance_id: "litert".to_string(),
                        service: service_by_id("litert"),
                        credentials: ServiceCredentials {
                            api_key: String::new(),
                            model_id,
                            base_url: String::new(),
                            thinking_effort: "off".to_string(),
                            is_managed_route: false,
                            is_free_managed_route: false,
                        },
                        fallback_display_name: Some("Local Voice Narrator".to_string()),
                    });
                }
            }
        }

        let mut candidates = self.build_candidates();
        if candidates.is_empty() {
            return None;
        }
        let mut primary = candidates.remove(0);
        if primary.service.is_on_device && (!allow_local || self.local_llama.is_busy()) {
            return None;
        }
        primary.credentials.thinking_effort = "off".to_string();
        Some(primary)
    }

    /// Produces smooth, friendly, task-aware spoken prose for a final chat reply (`raw_text`).
    ///
    /// For short plain conversational replies, runs our deterministic speech cleaner immediately
    /// (zero LLM latency). For dense formatted reports (code blocks, markdown tables, multi-bullet
    /// lists, or long technical replies) when **Conversational Voice Agent** is enabled, runs a
    /// fast, tool-less, thinking-off narration pass preferring any already-loaded idle local model
    /// (0 MB extra VRAM) with a 7-second timeout and automatic deterministic fallback.
    pub async fn prepare_spoken_narration(&self, raw_text: &str) -> String {
        let fallback = gestu_win::tts::prepare_conversational_speech(raw_text);
        if fallback.trim().is_empty() {
            return String::new();
        }
        if !self.settings.voice_conversational_agent() || !needs_voice_agent_rewrite(raw_text) {
            return fallback;
        }

        let Some(narrator) = self.voice_narrator_candidate(true) else {
            return fallback;
        };

        let persona = self.settings.voice_agent_persona();
        let task_ctx = self.active_voice_task_context();
        let sys_prompt =
            build_voice_narrator_system_prompt(&persona, task_ctx.as_deref(), None, false);

        let source_excerpt: String = raw_text.chars().take(4_500).collect();
        let req_msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(format!(
                "Rewrite this assistant reply into friendly, natural spoken English:\n\n{source_excerpt}"
            ))],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };

        let rewrite_fut = self.engine.run_turn_with_options(
            TurnParams {
                candidates: vec![narrator],
                history: vec![req_msg],
                system_prompt: Some(sys_prompt),
                request_timeout: Some(Duration::from_secs(7)),
                allow_tools: false,
            },
            None,
            None,
            None,
            TurnOptions {
                total_privacy: Some(self.settings.total_privacy_mode()),
                dry_run: Some(true),
                wire_tap_agent: Some("main/voice-reply".to_string()),
                ..Default::default()
            },
        );

        match tokio::time::timeout(Duration::from_secs(7), rewrite_fut).await {
            Ok(Ok(history)) => {
                if let Some(reply) = history
                    .iter()
                    .rev()
                    .find(|m| m.role == ChatRole::Assistant && !m.status_note)
                {
                    let cleaned = gestu_win::tts::prepare_conversational_speech(&reply.text());
                    if cleaned.len() >= 12 {
                        return cleaned;
                    }
                }
                fallback
            }
            _ => fallback,
        }
    }

    /// Generates and speaks a brief mid-turn spoken progress summary while the active model is
    /// streaming thoughts or running multi-step tool loops, keeping the user informed like a live
    /// co-pilot without ever blocking or clobbering the final reply.
    pub fn speak_live_progress_update(
        self: &Arc<Self>,
        batch: LiveProgressBatch,
        main_turn_is_local: bool,
    ) {
        if self.capture.waiting.load(Ordering::SeqCst)
            || self.capture.barge_in.load(Ordering::SeqCst)
            || !self.is_streaming.load(Ordering::SeqCst)
            || read_recover(&self.is_speaking_msg_id).is_some()
        {
            return;
        }
        if self.voice_narrating.swap(true, Ordering::SeqCst) {
            return;
        }

        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            struct Guard(Arc<AppController>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.voice_narrating.store(false, Ordering::SeqCst);
                }
            }
            let _guard = Guard(this.clone());

            let fallback = summarize_live_thought_fallback(&batch);
            let allow_local = !main_turn_is_local;
            let spoken = if this.settings.voice_conversational_agent()
                && let Some(narrator) = this.voice_narrator_candidate(allow_local)
            {
                let persona = this.settings.voice_agent_persona();
                let task_ctx = this.active_voice_task_context();
                let sys_prompt = build_voice_narrator_system_prompt(
                    &persona,
                    task_ctx.as_deref(),
                    (!batch.prior_spoken.is_empty()).then_some(batch.prior_spoken.as_str()),
                    true,
                );
                let mut user_payload = String::new();
                if !batch.tools.is_empty() {
                    let actions: Vec<String> =
                        batch.tools.iter().map(|t| humanize_tool_name(t)).collect();
                    user_payload.push_str("Recent actions: ");
                    user_payload.push_str(&actions.join(", "));
                    user_payload.push('\n');
                }
                if !batch.commentary.trim().is_empty() {
                    user_payload.push_str("Assistant note: ");
                    user_payload.push_str(batch.commentary.trim());
                    user_payload.push('\n');
                }
                if !batch.reasoning_excerpt.trim().is_empty() {
                    let tail: String = batch
                        .reasoning_excerpt
                        .chars()
                        .rev()
                        .take(1_400)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    user_payload.push_str("Latest thoughts:\n");
                    user_payload.push_str(tail.trim());
                }
                let req_msg = ChatMessage {
                    id: uuid::Uuid::new_v4().to_string(),
                    role: ChatRole::User,
                    parts: vec![MessagePart::Text(user_payload)],
                    attachments: Vec::new(),
                    ui_submission: None,
                    pending: false,
                    fallback_service_name: None,
                    status_note: false,
                    responses_id: None,
                    timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
                    stat: None,
                    created_files: Vec::new(),
                };
                let fut = this.engine.run_turn_with_options(
                    TurnParams {
                        candidates: vec![narrator],
                        history: vec![req_msg],
                        system_prompt: Some(sys_prompt),
                        request_timeout: Some(Duration::from_secs(4)),
                        allow_tools: false,
                    },
                    None,
                    None,
                    None,
                    TurnOptions {
                        total_privacy: Some(this.settings.total_privacy_mode()),
                        dry_run: Some(true),
                        wire_tap_agent: Some("main/voice-copilot".to_string()),
                        ..Default::default()
                    },
                );
                match tokio::time::timeout(Duration::from_secs(4), fut).await {
                    Ok(Ok(history)) => history
                        .iter()
                        .rev()
                        .find(|m| m.role == ChatRole::Assistant && !m.status_note)
                        .map(|m| gestu_win::tts::prepare_conversational_speech(&m.text()))
                        .filter(|s| s.len() >= 10)
                        .unwrap_or(fallback),
                    _ => fallback,
                }
            } else {
                fallback
            };

            let spoken = clip_spoken_sentences(spoken.trim(), 2, 240);
            if spoken.is_empty() {
                return;
            }
            // Race check: never talk over a final reply, after barge-in, or after the turn ended.
            if !this.is_streaming.load(Ordering::SeqCst)
                || this.capture.waiting.load(Ordering::SeqCst)
                || this.capture.barge_in.load(Ordering::SeqCst)
                || (!this.voice_mode() && !this.settings.read_replies_aloud())
                || read_recover(&this.is_speaking_msg_id).is_some()
            {
                return;
            }

            let msg_id = format!("{LIVE_PROGRESS_SPEECH_PREFIX}{}", uuid::Uuid::new_v4());
            let mut cancel_rx = this.speech_epoch.subscribe();
            let my_epoch = *cancel_rx.borrow();
            if this.capture.persistent_mic.load(Ordering::SeqCst)
                && this.is_dictating.load(Ordering::SeqCst)
            {
                let _ = this.stt.enter_commands_mode();
            }
            *write_recover(&this.voice_live_status) = spoken.clone();
            *write_recover(&this.is_speaking_msg_id) = Some(msg_id.clone());
            let _ = this.ui_tx.send(UiNotification::Refresh);

            let sherpa_req = this.active_sherpa_request();
            let res = if let Some(req) = sherpa_req {
                this.tts.speak_with_sherpa(&spoken, &req).await
            } else {
                let voice = {
                    let v = this.speech_voice();
                    if v.trim().is_empty() { None } else { Some(v) }
                };
                let speed = this.settings.tts_speed();
                let pitch = this.settings.tts_pitch();
                this.tts
                    .speak_with_model(&spoken, voice.as_deref(), speed, pitch, None)
                    .await
            };
            if res.is_err() {
                let mut g = write_recover(&this.is_speaking_msg_id);
                if g.as_deref() == Some(msg_id.as_str()) {
                    *g = None;
                }
                let _ = this.ui_tx.send(UiNotification::Refresh);
                return;
            }
            if *cancel_rx.borrow() != my_epoch
                || read_recover(&this.is_speaking_msg_id).as_deref() != Some(msg_id.as_str())
            {
                this.tts.stop();
                return;
            }

            loop {
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        this.tts.stop();
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(40)) => {}
                }
                if *cancel_rx.borrow() != my_epoch
                    || read_recover(&this.is_speaking_msg_id).as_deref() != Some(msg_id.as_str())
                {
                    break;
                }
                if !this.tts.is_speaking() {
                    let mut g = write_recover(&this.is_speaking_msg_id);
                    if g.as_deref() == Some(msg_id.as_str()) {
                        *g = None;
                    }
                    drop(g);
                    let _ = this.ui_tx.send(UiNotification::Refresh);
                    if !this.is_streaming.load(Ordering::SeqCst) {
                        this.resume_voice_listening();
                    }
                    break;
                }
            }
        });
    }

    /// Cuts off Jenny immediately (mid-sentence if speaking) and re-opens the microphone right
    /// away so the user can give their next command or steer an active agent turn seamlessly.
    pub fn interrupt_and_listen(self: &Arc<Self>) {
        self.stop_speaking();
        write_recover(&self.voice_live_status).clear();
        if !self.voice_mode() {
            return;
        }
        self.capture.waiting.store(false, Ordering::SeqCst);
        self.capture.processing.store(false, Ordering::SeqCst);
        self.capture.turn_dispatched.store(false, Ordering::SeqCst);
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
        self.stop_speaking();
        write_recover(&self.voice_live_status).clear();
        write_recover(&self.dictation_partial).clear();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn voice_mode(&self) -> bool {
        self.voice_mode.load(Ordering::SeqCst)
    }

    pub fn voice_phase(&self) -> VoicePhase {
        self.capture.phase(compute_voice_phase(
            self.voice_mode(),
            read_recover(&self.is_speaking_msg_id).is_some(),
            self.is_streaming.load(Ordering::SeqCst),
            self.is_dictating.load(Ordering::SeqCst),
        ))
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
            } else if self.settings.wake_word_always_on()
                && self.speech_pack.ready.load(Ordering::Acquire)
            {
                self.start_background_wake_standby();
            } else {
                self.end_voice_session();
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
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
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
        self.capture.persistent_mic.store(persistent, Ordering::SeqCst);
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

    /// Listens for the next turn, when a conversation is on and nothing else is happening.
    pub fn resume_voice_listening(self: &Arc<Self>) {
        if !self.voice_mode()
            || read_recover(&self.is_speaking_msg_id).is_some()
            || (self.is_streaming.load(Ordering::SeqCst)
                && !self.capture.barge_in.load(Ordering::SeqCst))
        {
            return;
        }
        if self.capture.persistent_mic.load(Ordering::SeqCst)
            && self.is_dictating.load(Ordering::SeqCst)
        {
            if self.capture.take_resume_needed()
                && !self.stt.resume_turn()
                && std::env::var("GESTU_FAKE_STT").as_deref() != Ok("1")
            {
                self.end_voice_session();
                let _ = self.ui_tx.send(UiNotification::StatusMessage(
                    "The voice microphone stopped. Start a new session.".into(),
                ));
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

    /// A finished utterance during a conversation: stop listening (or switch persistent mic into
    /// barge-in command mode) and send it as the next turn (or mid-turn steering).
    /// Returns false when no conversation is on, so dictation fills the composer as usual.
    pub fn voice_take_utterance(self: &Arc<Self>, text: &str) -> bool {
        if !self.voice_mode() {
            return false;
        }
        self.capture.processing.store(false, Ordering::SeqCst);
        if is_end_phrase(text) {
            self.end_voice_session();
            return true;
        }
        self.voice_silent_restarts.store(0, Ordering::SeqCst);
        self.capture.barge_in.store(false, Ordering::SeqCst);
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
            self.stop_speaking();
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
            self.end_voice_session();
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Voice microphone disconnected.".into(),
            ));
            return;
        }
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
        assert!(is_end_phrase("stop recording"));
        assert!(!is_end_phrase("Tell me when to stop listening."));
        assert!(!is_end_phrase("Let's chill out after we finish this game."));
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
        assert_eq!(compute_voice_phase(false, false, false, true), VoicePhase::Off);
        assert_eq!(compute_voice_phase(true, true, true, true), VoicePhase::Speaking);
        assert_eq!(compute_voice_phase(true, false, true, false), VoicePhase::Thinking);
        assert_eq!(compute_voice_phase(true, false, false, true), VoicePhase::Listening);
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
    fn voice_agent_rewrite_detector_skips_short_chat_and_catches_dense_reports() {
        assert!(!needs_voice_agent_rewrite(
            "Sure, I can help you plan your afternoon. What would you like to tackle first?"
        ));
        assert!(needs_voice_agent_rewrite(
            "### Summary\n- Fixed loop guard\n- Added wait_ms\n- Rebuilt release"
        ));
        assert!(needs_voice_agent_rewrite(
            "Here is the snippet:\n```rust\nfn main() {}\n```"
        ));
        assert!(needs_voice_agent_rewrite(
            "| Model | Speed |\n| :--- | :--- |\n| Qwen4 | 55 tok/s |"
        ));
    }

    #[test]
    fn live_thought_accumulator_paces_updates_and_builds_fallback_prose() {
        let t0 = Instant::now();
        let mut acc = LiveThoughtAccumulator::new(t0);
        acc.push_reasoning("Checking the dealer upcard and our hand total right now.\n\nWe have a hard 11 against a dealer 6, so doubling down is clearly the optimal basic strategy move.\n\nLet me click the double button on the table now.");
        acc.push_tool("browser_screenshot");
        acc.push_tool("browser_click");

        // Too early at +1s -> waits until min initial gap (3.5s)
        assert!(acc.take_batch(t0 + Duration::from_secs(1)).is_none());

        // Fires cleanly at +4s
        let batch = acc.take_batch(t0 + Duration::from_secs(4)).expect("first live batch");
        assert_eq!(batch.tools.len(), 2);
        let fallback = summarize_live_thought_fallback(&batch);
        assert!(fallback.contains("double"), "got: {fallback}");

        // Cooldown prevents spamming right after
        acc.record_spoken(&fallback);
        acc.push_tool("browser_screenshot");
        acc.push_reasoning("Waiting for the dealer hole card reveal and updating our running bankroll total after this double down.");
        assert!(acc.take_batch(t0 + Duration::from_secs(7)).is_none());

        // Second update fires cleanly once 7s have passed with new progress
        let batch2 = acc.take_batch(t0 + Duration::from_secs(12)).expect("second live batch");
        assert!(batch2.prior_spoken.contains("double"));
    }

    #[test]
    fn voice_narrator_prompt_includes_friendly_persona_and_task_context() {
        let p = build_voice_narrator_system_prompt(
            "You are Jenny, friendly co-pilot.",
            Some("Play Power Pairs Blackjack using basic strategy"),
            Some("Placing a fifty dollar bet now."),
            true,
        );
        assert!(p.contains("You are Jenny, friendly co-pilot."));
        assert!(p.contains("Play Power Pairs Blackjack"));
        assert!(p.contains("Placing a fifty dollar bet now."));
        assert!(p.contains("under 28 words"));
    }
}
