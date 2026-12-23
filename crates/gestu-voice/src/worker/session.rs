//! The wake-word session runs only after explicit activation. Keep background
//! speech in this process and never forward a transcript outside an open turn.
use super::{FinalRecognizer, ListenOptions, Listener, audio};
use crate::preprocess;
#[cfg(test)]
mod live_replay;
mod preview;
use std::{
    collections::VecDeque,
    io::{self, BufRead},
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionStart {
    Once,
    VoiceChat,
    HandsFree,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Mode {
    Once,
    Waiting,
    /// Wake-word only after silence. An outstanding reply can still take the floor.
    Idle,
    Listening,
    Commands,
}

/// Coalesce packets for the ticker. The recognizer alone owns the audio.
/// Silence, wake-word standby and speaker echo produce no meter traffic.
#[derive(Default)]
struct InputMeter {
    peak: f32,
    last: Option<Instant>,
}

impl InputMeter {
    fn sample(&mut self, mode: Mode, now: Instant, rms: f32, threshold: f32) -> Option<u8> {
        if !mode.accepts_turn() {
            *self = Self::default();
            return None;
        }
        if rms > threshold && rms.is_finite() {
            self.peak = self.peak.max(rms - threshold);
        }
        if self.peak == 0.0
            || self
                .last
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(40))
        {
            return None;
        }
        self.last = Some(now);
        let peak = std::mem::take(&mut self.peak);
        Some(((peak / 0.19).sqrt() * 100.).round().clamp(1., 100.) as u8)
    }
}

#[test]
fn input_meter_tracks_sound_only_in_open_turns() {
    let mut meter = InputMeter::default();
    let t = Instant::now();
    let mut put = |mode, ms, level| meter.sample(mode, t + Duration::from_millis(ms), level, 0.006);
    assert_eq!(put(Mode::Waiting, 0, 0.5), None);
    assert_eq!(put(Mode::Listening, 1, 0.003), None);
    let quiet = put(Mode::Listening, 2, 0.016).unwrap();
    assert_eq!(put(Mode::Listening, 16, 0.14), None);
    assert!(put(Mode::Listening, 42, 0.).unwrap() > quiet);
    assert_eq!(put(Mode::Listening, 44, 0.5), None);
    assert_eq!(put(Mode::Commands, 100, 0.5), None);
    assert_eq!(put(Mode::Listening, 130, 0.), None);
    assert_eq!(put(Mode::Listening, 160, 1.), Some(100));
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Control {
    Wake,
    Interrupt,
    Sleep,
    End,
    Mute,
}

#[derive(Copy, Clone, Debug)]
enum ParentCommand {
    Resume(Instant),
    EnterCommands,
    EnterStandby,
}

fn normalize_phrase(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_standalone_interrupt(normalized: &str) -> bool {
    matches!(
        normalized,
        "stop"
            | "stop now"
            | "quiet"
            | "silence"
            | "cancel"
            | "enough"
            | "hush"
            | "shush"
            | "mute"
            | "wait"
            | "skip"
            | "interrupt"
    )
}

fn is_standalone_single_word_trigger(normalized: &str) -> bool {
    is_standalone_interrupt(normalized) || matches!(normalized, "agent" | "chill")
}

/// Called only after a leading interruption was verified by the streaming
/// recognizer. The offline pass can merge the fast "stop talking" syllables.
/// Never treat that homophone as an interruption on its own.
fn after_verified_cue(transcript: &str) -> &str {
    if let Some(rest) = crate::interruption_remainder(transcript) {
        return rest;
    }
    if let Some((cue, rest)) = transcript.split_once(',')
        && cue.trim().eq_ignore_ascii_case("stoking")
    {
        return rest.trim_start();
    }
    transcript
}

#[test]
fn offline_merge_needs_a_verified_cue() {
    let words = "Stoking, what is the capital of Italy?";
    assert!(crate::interruption_remainder(words).is_none());
    assert_eq!(after_verified_cue(words), "what is the capital of Italy?");
    assert_eq!(after_verified_cue("Stoking the fire"), "Stoking the fire");
    assert_eq!(
        after_verified_cue("What is the total?"),
        "What is the total?"
    );
}

fn control(text: &str) -> Option<Control> {
    // The English recognizer spells this proper name phonetically. Only
    // accept the whole phrase, never a substring in an unrelated sentence.
    let normalized = normalize_phrase(text);
    match normalized.as_str() {
        "hey gestu" | "hey ges tu" | "hey jestu" | "hey jest you" | "hey gest you"
        | "hey ges too" | "hey guess too" | "hey guess two" | "hey guess 2" | "hey guess to"
        | "hey guest two" | "hey guest 2" | "hey guest to" | "hey guest too" | "hey guest you"
        | "hey gest two" | "hey gest 2" | "hey gest to" | "hey gess two" | "hey gess to"
        | "hey gestoo" | "hey gas two" | "hey jes two" | "hey gets two" | "hey gets to"
        | "hey just two" | "hey jester" | "hey gesture" | "hey gesto" | "hey gesta"
        | "hey gester" | "hey jesto" | "hey chester" | "hey justo" | "hey jess" | "hey jest"
        | "hey gess" | "hey gest" | "hi gestu" | "hi guess two" | "hi guest" | "hi jester"
        | "hi gesture" | "okay gestu" | "ok gestu" | "alright gestu" | "all right gestu"
        | "hay gestu" | "hay guess two" | "hay guess too" | "hay guess to" | "a gestu"
        | "a guess two" | "hey g" | "hey gee" | "hey jee" | "hey ji" | "hey je" | "hey ge"
        | "hay g" | "h g" | "hi g" | "agent" | "hey agent" | "hay agent" | "hi agent"
        | "yo agent" | "a agent" | "hey a gent" | "hey agents" | "hey asian" | "hey aging"
        | "okay agent" | "ok agent" | "one more thing" | "one more ting" | "one more think"
        | "one more things" | "one more tings" | "1 more thing" | "1 more ting" => {
            Some(Control::Wake)
        }
        // Jenny's British pronunciation often decodes as a soft J and a weak H.
        phrase
            if matches!(
                phrase.split_once(' '),
                Some((
                    "hey" | "he" | "a" | "hay",
                    "jesu" | "jessu" | "jess u" | "gestu" | "guess" | "guest"
                ))
            ) =>
        {
            Some(Control::Wake)
        }
        "stop talking"
        | "stop talking to me"
        | "stop talking please"
        | "stopped talking"
        | "and stopped talking"
        | "and stop talking"
        | "stop dictating"
        | "stop dictating to me"
        | "stop dictating please"
        | "stop dictation"
        | "stopped dictating"
        | "and stop dictating"
        | "and stopped dictating"
        | "stop speaking"
        | "stop speaking to me"
        | "stop reading"
        | "stop reading to me"
        | "stop narrating"
        | "quit talking"
        | "don t talk"
        | "dont talk"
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
        | "be quiet"
        | "be quiet please"
        | "quiet please"
        | "quiet down"
        | "shut up"
        | "never mind"
        | "nevermind"
        | "hold on"
        | "hold on a sec"
        | "hold on a second"
        | "hang on"
        | "hang on a sec"
        | "hang on a second"
        | "wait a second"
        | "wait a sec"
        | "just a sec"
        | "just a second"
        | "just a moment"
        | "one sec"
        | "one second"
        | "bear with me"
        | "pause"
        | "pause please"
        | "excuse me"
        | "skip that"
        | "next command"
        | "cut it out"
        | "alright stop"
        | "all right stop"
        | "let me interrupt" => Some(Control::Interrupt),
        "go to sleep" | "sleep now" | "go on standby" | "standby" => Some(Control::Sleep),
        "mute mic"
        | "mute the mic"
        | "mute microphone"
        | "turn off voice"
        | "turn off mic"
        | "turn off the mic"
        | "switch off voice"
        | "shut off voice" => Some(Control::Mute),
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
        | "stop voice chat" => Some(Control::End),
        other if is_standalone_interrupt(other) => Some(Control::Interrupt),
        _ => None,
    }
}

fn strip_end_fillers(norm: &str) -> String {
    let mut words = norm.split_whitespace().collect::<Vec<_>>();
    loop {
        match words.as_slice() {
            ["hey", "gestu", ..]
            | ["hey", "jenny", ..]
            | ["all", "right", ..] => {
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

/// Supports one-breath wake commands in standby mode (e.g. "Hey G, check my downloads",
/// "Hey Agent, summarize this", "One more thing, check the logs"). Requires the wake
/// phrase to appear at the very start followed by a real prompt (at least 2 words),
/// avoiding false wakes from ambient conversation like "they said hey gestu".
fn strip_wake_prefix(text: &str) -> Option<String> {
    let mut trimmed = text.trim();
    // Skip a single brief conversational filler before the wake phrase (e.g. "Erm, hey agent, ...")
    for filler in [
        "uh", "um", "er", "erm", "oh", "ah", "well", "so", "yeah", "aye", "right", "alright", "ok",
        "okay",
    ] {
        let lower_tmp = trimmed.to_ascii_lowercase();
        if let Some(after_filler) = lower_tmp.strip_prefix(filler)
            && after_filler
                .chars()
                .next()
                .is_some_and(|c| !c.is_alphanumeric())
        {
            let skip = trimmed.len() - after_filler.len();
            trimmed = trimmed[skip..]
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim();
            break;
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    for prefix in [
        "hey gestu",
        "hi gestu",
        "okay gestu",
        "ok gestu",
        "alright gestu",
        "hey guess two",
        "hey guess too",
        "hey guess to",
        "hey guess 2",
        "hey guest two",
        "hey guest too",
        "hey guest to",
        "hey guest you",
        "hey guest",
        "hi guest",
        "hey gest two",
        "hey gest to",
        "hey gest you",
        "hey gesto",
        "hey gesta",
        "hey gester",
        "hey jest you",
        "hey jesu",
        "hey jesto",
        "hey jester",
        "hey gesture",
        "hey chester",
        "hey justo",
        "hey jess",
        "hey agent",
        "hay agent",
        "hi agent",
        "hey a gent",
        "okay agent",
        "ok agent",
        "hey gee",
        "hey g",
        "one more thing",
        "one more ting",
        "1 more thing",
        "1 more ting",
    ] {
        if let Some(after) = lower.strip_prefix(prefix) {
            // Require a word boundary right after the prefix.
            if let Some(first) = after.chars().next()
                && first.is_alphanumeric()
            {
                continue;
            }
            let rest = trimmed[prefix.len()..]
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim();
            if rest.split_whitespace().count() >= 2 {
                return Some(rest.to_string());
            }
        }
    }
    None
}

impl Mode {
    fn standby(self) -> bool {
        matches!(self, Self::Waiting | Self::Idle)
    }

    fn enter_playback(&mut self) -> bool {
        if !matches!(self, Self::Listening | Self::Idle) {
            return false;
        }
        *self = Self::Commands;
        true
    }

    fn accepts_turn(self) -> bool {
        matches!(self, Self::Once | Self::Listening)
    }

    fn command(&mut self, text: &str) -> Option<&'static str> {
        if *self == Self::Once {
            return None;
        }
        // During playback (`Commands`), the recognizer can join the end of the speaker's
        // sentence to the interruption or stop command, so match trailing 1..=4 words (with
        // single-word "stop"/"wait"/"agent"/"chill" guarded). In standby (`Waiting`), allow
        // stripping at most one stray leading filler/noise syllable ("uh", "oh", "the", "yeah",
        // "so") so real ambient sentences like "they said hey Gestu" still never false-wake.
        let command = if *self == Self::Commands {
            let norm = normalize_phrase(text);
            let words = norm.split_whitespace().collect::<Vec<_>>();
            control(&norm).or_else(|| {
                for tail_len in [4usize, 3, 2, 1] {
                    if words.len() >= tail_len {
                        let tail = words[words.len() - tail_len..].join(" ");
                        if tail_len == 1
                            && is_standalone_single_word_trigger(&tail)
                            && words.len() > 2
                        {
                            continue;
                        }
                        if let Some(
                            c @ (Control::Interrupt | Control::End | Control::Mute | Control::Wake),
                        ) = control(&tail)
                        {
                            return Some(c);
                        }
                    }
                }
                None
            })
        } else if self.standby() {
            let norm = normalize_phrase(text);
            control(&norm)
                .or_else(|| {
                    let (first, rest) = norm.split_once(' ')?;
                    matches!(
                        first,
                        "uh" | "um"
                            | "er"
                            | "erm"
                            | "oh"
                            | "ah"
                            | "eh"
                            | "hm"
                            | "hmm"
                            | "the"
                            | "a"
                            | "so"
                            | "well"
                            | "yeah"
                            | "aye"
                            | "right"
                            | "alright"
                            | "ok"
                            | "okay"
                    )
                    .then(|| control(rest))
                    .flatten()
                })
                .or_else(|| {
                    let stripped = strip_end_fillers(&norm);
                    (stripped != norm)
                        .then(|| control(&stripped))
                        .flatten()
                        .filter(|c| matches!(c, Control::End | Control::Mute))
                })
        } else {
            let norm = normalize_phrase(text);
            control(&norm).or_else(|| {
                let stripped = strip_end_fillers(&norm);
                (stripped != norm)
                    .then(|| control(&stripped))
                    .flatten()
                    .filter(|c| {
                        matches!(c, Control::End | Control::Mute | Control::Sleep)
                            || (*c == Control::Interrupt && stripped.contains(' '))
                    })
            })
        };
        match command? {
            Control::Mute => Some("CONTROL:MUTE"),
            Control::End => {
                *self = Self::Waiting;
                Some("CONTROL:END")
            }
            Control::Wake if self.standby() => {
                *self = Self::Listening;
                Some("CONTROL:AWAKE")
            }
            Control::Wake if *self == Self::Commands => Some("CONTROL:INTERRUPT"),
            Control::Sleep => {
                *self = Self::Waiting;
                Some("CONTROL:SLEEP")
            }
            Control::Interrupt if matches!(*self, Self::Commands | Self::Listening) => {
                Some("CONTROL:INTERRUPT")
            }
            _ => Some(""), // Consume repeated wake/interrupt without sending it.
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct ControlEffect {
    reset_audio: bool,
    emit: Option<&'static str>,
    exit: bool,
}

/// Core persistent-session mode & parent-command state machine, shared directly by `run_session`
/// and unit tests so mode transitions and RESUME/soft-end guarantees stay verified without audio.
#[derive(Debug)]
struct SessionControl {
    mode: Mode,
    resume: Option<Instant>,
    interrupted_at: Option<Instant>,
    keep_cue_audio: bool,
    quiet: u32,
}

impl SessionControl {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            resume: None,
            interrupted_at: None,
            keep_cue_audio: false,
            quiet: 0,
        }
    }

    fn on_parent_command(&mut self, cmd: ParentCommand) -> ControlEffect {
        match cmd {
            ParentCommand::Resume(when) => {
                // Accept RESUME in every persistent mode (Commands, Listening, Idle, Waiting)
                // so the parent's `capture.ready` never stalls on `VoicePhase::Starting`.
                if self.mode != Mode::Once {
                    self.resume = Some(self.interrupted_at.take().unwrap_or(when));
                }
                ControlEffect {
                    reset_audio: false,
                    emit: None,
                    exit: false,
                }
            }
            ParentCommand::EnterCommands => {
                self.resume = None;
                self.interrupted_at = None;
                self.keep_cue_audio = false;
                if self.mode.enter_playback() {
                    self.quiet = 0;
                    ControlEffect {
                        reset_audio: true,
                        emit: None,
                        exit: false,
                    }
                } else {
                    ControlEffect {
                        reset_audio: false,
                        emit: None,
                        exit: false,
                    }
                }
            }
            ParentCommand::EnterStandby => {
                self.resume = None;
                self.interrupted_at = None;
                self.keep_cue_audio = false;
                self.quiet = 0;
                self.mode = Mode::Waiting;
                ControlEffect {
                    reset_audio: true,
                    emit: Some("CONTROL:SLEEP"),
                    exit: false,
                }
            }
        }
    }

    fn poll_resume(&mut self, captured: Instant) -> Option<ControlEffect> {
        let when = self.resume?;
        if captured < when {
            return None;
        }
        let reset_audio = !self.keep_cue_audio;
        self.mode = Mode::Listening;
        self.quiet = 0;
        self.resume = None;
        Some(ControlEffect {
            reset_audio,
            emit: Some("CONTROL:AWAKE"),
            exit: false,
        })
    }

    fn apply_command(&mut self, text: &str) -> Option<ControlEffect> {
        let event = self.mode.command(text)?;
        self.quiet = 0;
        match event {
            "CONTROL:MUTE" => Some(ControlEffect {
                reset_audio: true,
                emit: Some(event),
                exit: true,
            }),
            "CONTROL:END" | "CONTROL:SLEEP" => {
                self.resume = None;
                self.interrupted_at = None;
                self.keep_cue_audio = false;
                Some(ControlEffect {
                    reset_audio: true,
                    emit: Some(event),
                    exit: false,
                })
            }
            "" => Some(ControlEffect {
                reset_audio: false,
                emit: None,
                exit: false,
            }),
            ev => Some(ControlEffect {
                reset_audio: false,
                emit: Some(ev),
                exit: false,
            }),
        }
    }
}

pub(super) fn listen(root: &Path, start: SessionStart, opts: &ListenOptions) -> Result<(), String> {
    let (mode, auto_sleep_on_quiet) = match start {
        SessionStart::Once => (Mode::Once, false),
        SessionStart::VoiceChat => (Mode::Listening, false),
        SessionStart::HandsFree => (Mode::Waiting, true),
    };
    let persistent = start != SessionStart::Once;
    let (tx, rx) = mpsc::sync_channel(8);
    if persistent {
        // EOF also disarms the microphone if the parent unexpectedly exits.
        std::thread::spawn(move || {
            for line in io::stdin().lock().lines() {
                match line.as_deref().ok() {
                    Some("RESUME") => {
                        let _ = tx.try_send(ParentCommand::Resume(Instant::now()));
                    }
                    Some("COMMANDS") => {
                        let _ = tx.try_send(ParentCommand::EnterCommands);
                    }
                    Some("SLEEP") => {
                        let _ = tx.try_send(ParentCommand::EnterStandby);
                    }
                    _ => break,
                }
            }
        });
    }
    let device_name = opts.device_name.clone();
    run_session(
        root,
        mode,
        auto_sleep_on_quiet,
        opts,
        rx,
        |accept| audio::capture_with_device(device_name.as_deref(), accept),
        |line| println!("{line}"),
    )
}

type Accept<'a> = dyn FnMut(i32, &[f32], Instant) -> Result<bool, String> + 'a;

// Separate the device and protocol from turn handling so recorded fixtures
// can exercise the complete microphone loop without opening a real device.
fn run_session(
    root: &Path,
    initial_mode: Mode,
    auto_sleep_on_quiet: bool,
    opts: &ListenOptions,
    rx: mpsc::Receiver<ParentCommand>,
    capture: impl FnOnce(&mut Accept<'_>) -> Result<(), String>,
    mut emit: impl FnMut(&str),
) -> Result<(), String> {
    let hands_free = initial_mode != Mode::Once;
    let mut ctrl = SessionControl::new(initial_mode);
    let mut listener: Option<Listener> = None;
    let mut final_rec = None;
    let mut preview = preview::Preview::default();
    let mut speech: Vec<f32> = Vec::new();
    let mut pre_roll: VecDeque<f32> = VecDeque::new();
    let mut speech_started = false;
    let mut speech_active_ms: u32 = 0;
    let mut trailing_quiet_ms: u32 = 0;
    let mut noise_floor: f32 = 0.003;
    let mut meter = InputMeter::default();
    let mut speech_peak_rms: f32 = 0.0;
    let mut last_partial_change: Option<Instant> = None;
    let mut start = None;
    let mut final_turn = None;
    let pause_ms = (opts.pause_timeout_secs.clamp(0.7, 3.5) * 1000.0).round() as u32;
    capture(&mut |rate, samples, captured| {
        if hands_free {
            loop {
                match rx.try_recv() {
                    Ok(cmd) => {
                        let effect = ctrl.on_parent_command(cmd);
                        if effect.reset_audio {
                            preview.reset();
                            if let Some(eng) = listener.as_mut() {
                                eng.reset();
                            }
                            speech.clear();
                            pre_roll.clear();
                            speech_started = false;
                            speech_active_ms = 0;
                            trailing_quiet_ms = 0;
                            speech_peak_rms = 0.0;
                            last_partial_change = None;
                            start = None;
                        }
                        if let Some(ev) = effect.emit {
                            emit(ev);
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(true),
                }
            }
        }
        // Open the device first. The bounded audio queue continues collecting
        // initial words while the models load on this consumer thread.
        if listener.is_none() {
            emit("READY");
            listener = Some(Listener::new(root, opts.pause_timeout_secs)?);
            if final_rec.is_none() {
                // Keep the offline recognizer warm in persistent voice sessions so hotwords
                // ("Hey G", "Agent", "One more ting", "Chill out") and replies verify in ~150ms.
                final_rec = FinalRecognizer::load(root, &opts.asr_model_id)
                    .ok()
                    .map(std::sync::Arc::new);
            }
        }
        let engine = listener.as_mut().unwrap();
        if ctrl.resume.is_some() {
            let Some(effect) = ctrl.poll_resume(captured) else {
                return Ok(false);
            };
            // Only a leading, explicit cue can keep the current utterance.
            // Ordinary playback boundaries must discard queued speaker echo.
            if effect.reset_audio {
                preview.reset();
                engine.reset();
                speech.clear();
                pre_roll.clear();
                speech_started = false;
                speech_active_ms = 0;
                trailing_quiet_ms = 0;
                speech_peak_rms = 0.0;
                last_partial_change = None;
            }
            start = None;
            if let Some(ev) = effect.emit {
                emit(ev);
            }
        }
        let (changed, done) = engine.accept(rate, samples);
        let sr = rate.max(8_000) as usize;
        let pkt_ms = ((samples.len() as u64 * 1000) / sr as u64).max(1) as u32;
        let pre_roll_cap = sr; // 1.0 s pre-roll guarantees quiet initial syllables are never clipped
        let max_speech_samples = if ctrl.mode.accepts_turn() {
            sr.saturating_mul(110)
        } else {
            sr.saturating_mul(8)
        };
        let pkt_rms = preprocess::rms(samples);
        let onset_thresh = (noise_floor * 2.4).max(0.006);
        if let Some(level) = meter.sample(ctrl.mode, captured, pkt_rms, onset_thresh) {
            emit(&format!("LEVEL:{level}"));
        }
        if changed && !engine.partial.is_empty() {
            last_partial_change = Some(captured);
        }

        if !speech_started {
            if pkt_rms > onset_thresh || !engine.partial.is_empty() {
                speech_started = true;
                speech_active_ms = pkt_ms;
                trailing_quiet_ms = 0;
                speech_peak_rms = pkt_rms;
                start = Some(captured);
                speech.reserve(pre_roll.len() + samples.len());
                speech.extend(pre_roll.drain(..));
                speech.extend_from_slice(samples);
            } else {
                noise_floor = (noise_floor * 0.96 + pkt_rms * 0.04).clamp(0.0008, 0.035);
                pre_roll.extend(samples.iter().copied());
                if pre_roll.len() > pre_roll_cap {
                    let excess = pre_roll.len() - pre_roll_cap;
                    pre_roll.drain(..excess);
                }
            }
        } else {
            let elapsed = captured.duration_since(*start.get_or_insert(captured));
            if ctrl.mode.accepts_turn() && elapsed > Duration::from_secs(115) {
                return Err(
                    "Please pause between thoughts. The long recording was discarded.".into(),
                );
            }
            if speech.len() + samples.len() <= max_speech_samples {
                speech.extend_from_slice(samples);
            }
            // Track utterance peak so AGC release / ambient PC fan noise right after speech
            // still drops cleanly below `active_thresh` instead of stalling VAD forever.
            speech_peak_rms = (speech_peak_rms * 0.992).max(pkt_rms);
            let active_thresh = (noise_floor * 2.2).max(speech_peak_rms * 0.28).max(0.006);
            if pkt_rms > active_thresh {
                speech_active_ms = speech_active_ms.saturating_add(pkt_ms);
                trailing_quiet_ms = 0;
            } else {
                trailing_quiet_ms = trailing_quiet_ms.saturating_add(pkt_ms);
            }
        }

        let elapsed = captured.duration_since(*start.get_or_insert(captured));
        // A revised caption is display-only. Wake, interruption, endpoint
        // detection and the final fallback all use the original stream.
        if ctrl.mode.accepts_turn() && !engine.partial.is_empty() && !done {
            if let Some(caption) = preview.update(
                &engine.partial,
                &speech,
                rate,
                trailing_quiet_ms,
                final_rec.as_ref(),
            ) {
                emit(&format!("PARTIAL:{caption}"));
            }
        }
        // Waiting for silence while the speakers are playing can prevent a
        // barge-in or stop-recording command entirely. Fire immediately on a
        // complete command in a partial.
        if changed && ctrl.mode == Mode::Commands && !done && !ctrl.keep_cue_audio {
            let mut candidate = ctrl.mode;
            match candidate.command(&engine.partial) {
                Some("CONTROL:INTERRUPT") if normalize_phrase(&engine.partial) != "stop" => {
                    ctrl.interrupted_at = Some(captured);
                    emit("CONTROL:INTERRUPT");
                    // A partial lags behind the audio. The first words of the
                    // question may already be in the clip when the cue fires.
                    // Keep known cue variants such as "stopped talking" too.
                    // A command matched only at the end of echo must reset.
                    if crate::interruption_remainder(&engine.partial).is_some() {
                        ctrl.keep_cue_audio = true;
                        return Ok(false);
                    }
                    engine.reset();
                    speech.clear();
                    pre_roll.clear();
                    speech_started = false;
                    speech_active_ms = 0;
                    trailing_quiet_ms = 0;
                    speech_peak_rms = 0.0;
                    last_partial_change = None;
                    start = None;
                    return Ok(false);
                }
                Some(ev @ ("CONTROL:END" | "CONTROL:SLEEP")) => {
                    // Soft end / sleep transitions directly into warm wake-word standby
                    // (`Mode::Waiting`) instead of exiting so hotwords keep listening at 0ms.
                    ctrl.mode = Mode::Waiting;
                    ctrl.resume = None;
                    ctrl.interrupted_at = None;
                    ctrl.keep_cue_audio = false;
                    ctrl.quiet = 0;
                    preview.reset();
                    engine.reset();
                    speech.clear();
                    pre_roll.clear();
                    speech_started = false;
                    speech_active_ms = 0;
                    trailing_quiet_ms = 0;
                    speech_peak_rms = 0.0;
                    last_partial_change = None;
                    start = None;
                    emit(ev);
                    return Ok(false);
                }
                Some("CONTROL:MUTE") => {
                    emit("CONTROL:MUTE");
                    return Ok(true);
                }
                _ => {}
            }
        }

        // Energy-VAD & partial-settle endpoint backup:
        // - In Waiting/Commands, finalize short hotword clips after 450 ms of quiet OR
        //   450 ms with a settled non-empty partial (even over PC fan noise!) so hotwords
        //   feel instant and are always verified by Whisper/Parakeet.
        // - In Listening/Once, finalize after `pause_ms` of quiet if Zipformer missed an endpoint.
        let partial_settled = !ctrl.mode.accepts_turn()
            && (ctrl.mode != Mode::Commands || trailing_quiet_ms >= 180)
            && !engine.partial.is_empty()
            && last_partial_change.is_some_and(|t| {
                captured.saturating_duration_since(t) >= Duration::from_millis(450)
            });
        let vad_done = if ctrl.mode.accepts_turn() {
            speech_started && speech_active_ms >= 220 && trailing_quiet_ms >= pause_ms
        } else {
            (speech_started && speech_active_ms >= 140 && trailing_quiet_ms >= 450)
                || partial_settled
        };

        // Bound memory and model context even in a noisy room with no pauses (5s max for hotword clips).
        if !done && !vad_done && (ctrl.mode.accepts_turn() || elapsed < Duration::from_secs(5)) {
            return Ok(false);
        }
        preview.reset();
        let text = std::mem::take(&mut engine.partial);
        if ctrl.mode == Mode::Once {
            final_turn = Some((text, rate));
            return Ok(true);
        }
        let continued = std::mem::take(&mut ctrl.keep_cue_audio);
        if !continued && let Some(effect) = ctrl.apply_command(&text) {
            if let Some(ev) = effect.emit {
                emit(ev);
            } else if ctrl.mode == Mode::Listening {
                // A repeated wake word consumed the partial. Release the user's floor.
                emit("READY");
            }
            if effect.exit {
                return Ok(true);
            }
        } else if ctrl.mode.standby() || ctrl.mode == Mode::Commands {
            // Streaming Zipformer often mishears short hotwords ("Hey G" -> "H G",
            // "One more ting" -> "ONE MORNING", "Chill out" -> "SHE'LL OUSE").
            // Verify short spoken bursts with our warm cached Whisper/Parakeet recognizer!
            if speech_active_ms >= 160 && !speech.is_empty() {
                if final_rec.is_none() {
                    final_rec = FinalRecognizer::load(root, &opts.asr_model_id)
                        .ok()
                        .map(std::sync::Arc::new);
                }
                if let Some(rec) = final_rec.as_ref()
                    && let Ok(refined) = rec.transcribe(&text, rate, &speech)
                {
                    if ctrl.mode == Mode::Commands
                        && let Some(rest) = crate::interruption_remainder(&refined)
                        && !rest.is_empty()
                    {
                        if let Some(effect) = ctrl.apply_command(rest) {
                            if let Some(ev) = effect.emit {
                                emit(ev);
                            }
                            if effect.exit {
                                return Ok(true);
                            }
                        } else {
                            // One continuous utterance, already transcribed. Do not
                            // RESUME until its answer finishes or echo can leak in.
                            emit(&format!("CONTROL:FOLLOWUP:{rest}"));
                            ctrl.quiet = 0;
                        }
                    } else if !continued && let Some(effect) = ctrl.apply_command(&refined) {
                        if let Some(ev) = effect.emit {
                            emit(ev);
                        }
                        if effect.exit {
                            return Ok(true);
                        }
                    } else if ctrl.mode.standby()
                        && let Some(one_breath) = strip_wake_prefix(&refined)
                    {
                        emit("CONTROL:AWAKE");
                        ctrl.mode = Mode::Commands;
                        emit(&format!("FINAL:{one_breath}"));
                        ctrl.quiet = 0;
                    }
                }
            }
        } else if ctrl.mode == Mode::Listening {
            if text.is_empty() && speech_active_ms < 220 {
                if auto_sleep_on_quiet {
                    ctrl.quiet += 1;
                    if ctrl.quiet >= 3 {
                        ctrl.quiet = 0;
                        ctrl.resume = None;
                        ctrl.interrupted_at = None;
                        ctrl.keep_cue_audio = false;
                        ctrl.mode = Mode::Idle;
                        emit("CONTROL:IDLE");
                    }
                }
            } else {
                ctrl.quiet = 0;
                emit("PROCESSING");
                if final_rec.is_none() {
                    final_rec = Some(std::sync::Arc::new(FinalRecognizer::load(
                        root,
                        &opts.asr_model_id,
                    )?));
                }
                let result = final_rec
                    .as_ref()
                    .unwrap()
                    .transcribe(&text, rate, &speech)?;
                let result = if continued {
                    after_verified_cue(&result)
                } else {
                    result.as_str()
                };
                if let Some(effect) = ctrl.apply_command(result) {
                    if let Some(ev) = effect.emit {
                        emit(ev);
                    } else {
                        // Consumed no-op control phrase (e.g. repeated wake word while
                        // already listening): clear parent's "Transcribing…" state back to ready.
                        emit("READY");
                    }
                    if effect.exit {
                        return Ok(true);
                    }
                } else if !result.is_empty() {
                    ctrl.mode = Mode::Commands;
                    emit(&format!("FINAL:{result}"));
                } else {
                    // Empty offline result (e.g. brief noise burst filtered out): clear the
                    // parent's "Transcribing…" indicator back to "Listening...".
                    emit("READY");
                }
            }
        }
        start = None;
        engine.reset();
        speech.clear();
        pre_roll.clear();
        speech_started = false;
        speech_active_ms = 0;
        trailing_quiet_ms = 0;
        speech_peak_rms = 0.0;
        last_partial_change = None;
        Ok(false)
    })?;
    drop(listener);
    if let Some((partial, hz)) = final_turn {
        emit("PROCESSING");
        let rec = match final_rec {
            Some(r) => r,
            None => std::sync::Arc::new(FinalRecognizer::load(root, &opts.asr_model_id)?),
        };
        let text = rec.transcribe(&partial, hz, &speech)?;
        if !text.is_empty() {
            emit(&format!("FINAL:{text}"));
        }
    }
    emit("STOPPED");
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "requires GESTU_TEST_PACK and Parakeet v3, uses no microphone"]
fn interrupt_and_ask_in_one_breath() {
    use std::cell::Cell;
    let root = std::path::PathBuf::from(std::env::var_os("GESTU_TEST_PACK").unwrap());
    let voice = super::jenny(&root).unwrap();
    let opts = ListenOptions {
        asr_model_id: "parakeet-tdt-0.6b-v3".into(),
        pause_timeout_secs: 1.0,
        device_name: None,
    };
    let (tx, rx) = mpsc::channel();
    let now = Cell::new(Instant::now());
    let mut questions = Vec::new();
    run_session(
        &root,
        Mode::Commands,
        false,
        &opts,
        rx,
        |accept| {
            for speed in [1.0, 1.18] {
                for phrase in [
                    "Hold on, what is nine plus eight?",
                    "Stop talking, what is the capital of Italy?",
                    "One more thing, what is the opposite of north?",
                ] {
                    tx.send(ParentCommand::EnterCommands).unwrap();
                    let wave = super::generate(&voice, phrase, speed)?;
                    let resampler =
                        sherpa_onnx::LinearResampler::create(voice.sample_rate(), 16000).unwrap();
                    let mut samples = vec![0.; 8000];
                    samples.extend(resampler.resample(&wave, true));
                    samples.extend(vec![0.; 48000]);
                    for packet in samples.chunks(320) {
                        now.set(now.get() + Duration::from_millis(20));
                        assert!(!accept(16000, packet, now.get())?);
                    }
                }
            }
            Ok(())
        },
        |event| {
            if event == "CONTROL:INTERRUPT" {
                tx.send(ParentCommand::Resume(now.get())).unwrap();
            }
            if let Some(text) = event
                .strip_prefix("FINAL:")
                .or_else(|| event.strip_prefix("CONTROL:FOLLOWUP:"))
            {
                questions.push(
                    normalize_phrase(text)
                        .replace("nine", "9")
                        .replace("eight", "8"),
                );
            }
        },
    )
    .unwrap();
    let expected = [
        "what is 9 plus 8",
        "what is the capital of italy",
        "what is the opposite of north",
    ];
    assert_eq!(
        questions,
        expected.repeat(2),
        "Each cue must produce exactly one complete question"
    );
}

#[cfg(test)]
pub(super) fn assert_spoken_control(text: &str, expected: &str) {
    let mut mode = if expected == "CONTROL:AWAKE" {
        Mode::Waiting
    } else {
        Mode::Commands
    };
    assert_eq!(mode.command(text), Some(expected), "{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_standby_allows_a_report_but_explicit_sleep_stays_asleep() {
        let mut mode = Mode::Idle;
        assert!(!mode.accepts_turn());
        assert_eq!(mode.command("ambient conversation"), None);
        assert!(mode.enter_playback());
        assert_eq!(mode, Mode::Commands);
        assert_eq!(mode.command("Go to sleep"), Some("CONTROL:SLEEP"));
        assert!(!mode.enter_playback());
        assert_eq!(mode, Mode::Waiting);
        assert_eq!(mode.command("Hey Gestu"), Some("CONTROL:AWAKE"));
        assert!(mode.accepts_turn());
        assert_eq!(Mode::Idle.command("Hey Gestu"), Some("CONTROL:AWAKE"));
    }

    #[test]
    #[ignore = "requires the English speech pack, uses synthetic silence and no microphone"]
    fn quiet_task_readback_and_resume() {
        let root = std::path::PathBuf::from(std::env::var_os("GESTU_TEST_PACK").unwrap());
        let (tx, rx) = mpsc::sync_channel(2);
        let idle = std::cell::Cell::new(false);
        let mut events = Vec::new();
        run_session(
            &root,
            Mode::Listening,
            true,
            &ListenOptions::default(),
            rx,
            |accept| {
                let mut now = Instant::now();
                for _ in 0..6000 {
                    now += Duration::from_millis(10);
                    accept(16000, &[0.; 160], now)?;
                    if idle.get() {
                        break;
                    }
                }
                assert!(
                    idle.get(),
                    "silence should return hands-free to wake-word standby"
                );
                tx.send(ParentCommand::EnterCommands).unwrap();
                accept(16000, &[0.; 160], now)?;
                tx.send(ParentCommand::Resume(now)).unwrap();
                accept(16000, &[0.; 160], now + Duration::from_millis(10))?;
                Ok(())
            },
            |line| {
                if line == "CONTROL:IDLE" {
                    idle.set(true);
                }
                events.push(line.to_owned());
            },
        )
        .unwrap();
        assert_eq!(
            events,
            ["READY", "CONTROL:IDLE", "CONTROL:AWAKE", "STOPPED"]
        );
    }

    #[test]
    #[ignore = "requires the verified English pack; no microphone, chat requests or speakers"]
    fn spoken_commands_full_session() {
        let root = std::path::PathBuf::from(std::env::var_os("GESTU_TEST_PACK").unwrap());
        let voice = super::super::jenny(&root).unwrap();
        let rate = voice.sample_rate();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut events = Vec::new();
        run_session(
            &root,
            Mode::Waiting,
            true,
            &ListenOptions::default(),
            rx,
            |accept| {
                let mut now = Instant::now();
                for phrase in [
                    "First words matter today", // background, must not reach the parent
                    "Hey Gestu",
                    "First words matter today",
                    "First words matter today", // playback, must not reach the parent
                    "Stop talking",
                    "Go to sleep",
                    "First words matter today",
                    "Stop listening",
                ] {
                    let mut samples = super::super::generate(&voice, phrase, 1.)?;
                    samples.extend(vec![0.; rate as usize * 2]);
                    for chunk in samples.chunks((rate / 100) as usize) {
                        now += Duration::from_millis(10);
                        if accept(rate, chunk, now)? {
                            return Ok(());
                        }
                    }
                    if phrase == "Stop talking" {
                        tx.send(ParentCommand::Resume(now)).unwrap();
                    }
                }
                Ok(())
            },
            |line| {
                if !line.starts_with("PARTIAL:") {
                    println!("event => {line}");
                    events.push(line.to_owned());
                }
            },
        )
        .unwrap();
        assert_eq!(&events[..2], ["READY", "CONTROL:AWAKE"]);
        let levels: Vec<_> = events
            .iter()
            .filter_map(|e| e.strip_prefix("LEVEL:")?.parse::<u8>().ok())
            .collect();
        assert!(levels.len() >= 4 && levels.iter().min() < levels.iter().max());
        assert!(levels.iter().all(|v| (1..=100).contains(v)));
        assert!(
            events
                .iter()
                .any(|e| e.to_lowercase().starts_with("final:first words"))
        );
        assert!(events.contains(&"CONTROL:INTERRUPT".to_string()));
        assert!(events.contains(&"CONTROL:SLEEP".to_string()));
        assert!(events.contains(&"CONTROL:END".to_string()));
        assert_eq!(events.last().map(String::as_str), Some("STOPPED"));
    }

    #[test]
    #[ignore = "requires the verified English pack; exercises Hey G, Agent, One more ting, Hold on, Chill out end-to-end"]
    fn new_hotwords_wake_interrupt_and_end_via_final_recognizer() {
        let root = std::path::PathBuf::from(std::env::var_os("GESTU_TEST_PACK").unwrap());
        let voice = super::super::jenny(&root).unwrap();
        let rate = voice.sample_rate();
        let rs = sherpa_onnx::LinearResampler::create(rate, 16_000).unwrap();
        let (_tx, rx) = mpsc::sync_channel(4);
        let mut events = Vec::new();
        run_session(
            &root,
            Mode::Waiting,
            true,
            &ListenOptions::default(),
            rx,
            |accept| {
                let mut now = Instant::now();
                for phrase in [
                    "Hey G",
                    "Check my downloads folder please",
                    "One more ting",
                    "Go to sleep",
                    "Agent",
                    "Go to sleep",
                    "Hey Agent",
                    "Chill out",
                ] {
                    let mut raw = super::super::generate(&voice, phrase, 1.0)?;
                    raw.extend(vec![0.0; rate as usize * 2]);
                    rs.reset();
                    let at16 = rs.resample(&raw, true);
                    for chunk in at16.chunks(160) {
                        now += Duration::from_millis(10);
                        if accept(16_000, chunk, now)? {
                            return Ok(());
                        }
                    }
                }
                Ok(())
            },
            |line| {
                if !line.starts_with("PARTIAL:") && line != "PROCESSING" {
                    println!("hotword_event => {line}");
                    events.push(line.to_owned());
                }
            },
        )
        .unwrap();
        assert_eq!(
            &events[..2],
            ["READY", "CONTROL:AWAKE"],
            "Hey G should wake: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| e.to_lowercase().contains("downloads")),
            "Dictated turn should transcribe accurately: {events:?}"
        );
        assert!(
            events.contains(&"CONTROL:INTERRUPT".to_string()),
            "One more ting should interrupt playback/commands: {events:?}"
        );
        assert!(
            events
                .iter()
                .filter(|e| e.as_str() == "CONTROL:AWAKE")
                .count()
                >= 3,
            "Hey G, Agent, and Hey Agent should all wake: {events:?}"
        );
        assert!(
            events.contains(&"CONTROL:END".to_string()),
            "Chill out should end session: {events:?}"
        );
    }

    #[test]
    fn standby_and_playback_never_accept_ambient_words_as_turns() {
        let mut mode = Mode::Waiting;
        for text in [
            "hello",
            "they said hey Gestu",
            "Hey Gestu send a message",
            "listen",
        ] {
            assert_eq!(mode.command(text), None);
            assert!(!mode.accepts_turn());
        }
        assert_eq!(mode.command("Hey, Gestu!"), Some("CONTROL:AWAKE"));
        assert!(mode.accepts_turn());
        // New wake & interrupt phrases ("Hey G" and "One more thing" / "One more ting").
        mode = Mode::Waiting;
        assert_eq!(mode.command("Hey G!"), Some("CONTROL:AWAKE"));
        mode = Mode::Waiting;
        assert_eq!(mode.command("Hey Gee"), Some("CONTROL:AWAKE"));
        mode = Mode::Waiting;
        assert_eq!(mode.command("One more thing"), Some("CONTROL:AWAKE"));
        mode = Mode::Waiting;
        assert_eq!(mode.command("One more ting!"), Some("CONTROL:AWAKE"));
        mode = Mode::Waiting;
        assert_eq!(mode.command("Agent"), Some("CONTROL:AWAKE"));
        mode = Mode::Waiting;
        assert_eq!(mode.command("Hey Agent"), Some("CONTROL:AWAKE"));
        for phonetic in [
            "Hey Guess two",
            "Hey guess 2!",
            "Hey guest to",
            "Hey gest two",
            "uh hey agent",
            "the hey guess two",
            "oh hey gestu",
        ] {
            let mut m = Mode::Waiting;
            assert_eq!(m.command(phonetic), Some("CONTROL:AWAKE"), "{phonetic}");
        }
        assert_eq!(
            strip_wake_prefix("Hey guess two, check the logs."),
            Some("check the logs.".to_string())
        );
        assert_eq!(
            strip_wake_prefix("Uh, hey agent, check my files."),
            Some("check my files.".to_string())
        );
        // Embedded single word "agent" in a longer ambient sentence in Waiting mode must NOT wake.
        let mut ambient_wait = Mode::Waiting;
        assert_eq!(ambient_wait.command("I talked to a travel agent"), None);
        assert_eq!(mode.command("Tell me when to stop listening."), None);
        // Full sentences starting with "One more thing..." or mentioning "agent" in Listening mode pass through.
        assert_eq!(mode.command("One more thing, check the server logs."), None);
        assert_eq!(mode.command("Build an agent for my calendar."), None);
        mode = Mode::Commands;
        assert_eq!(mode.command("Hey Gestu"), Some("CONTROL:INTERRUPT"));
        assert_eq!(mode.command("Hey G"), Some("CONTROL:INTERRUPT"));
        assert_eq!(mode.command("...and then hey g"), Some("CONTROL:INTERRUPT"));
        assert_eq!(mode.command("Agent"), Some("CONTROL:INTERRUPT"));
        assert_eq!(
            mode.command("...and then hey agent"),
            Some("CONTROL:INTERRUPT")
        );
        // Embedded single word "agent" inside a long echoed sentence must NOT self-interrupt!
        assert_eq!(mode.command("I spawned a new coding agent"), None);
        assert_eq!(mode.command("One more ting"), Some("CONTROL:INTERRUPT"));
        assert_eq!(
            mode.command("...before you finish one more thing"),
            Some("CONTROL:INTERRUPT")
        );
        assert_eq!(mode.command("Hold on"), Some("CONTROL:INTERRUPT"));
        assert_eq!(
            mode.command("...and then wait a second"),
            Some("CONTROL:INTERRUPT")
        );
        assert_eq!(mode.command("Stop talking."), Some("CONTROL:INTERRUPT"));
        assert_eq!(mode.command("Stop"), Some("CONTROL:INTERRUPT"));
        assert_eq!(mode.command("Stop speaking!"), Some("CONTROL:INTERRUPT"));
        assert_eq!(
            mode.command("...reading the report stop reading"),
            Some("CONTROL:INTERRUPT")
        );
        assert_eq!(
            mode.command("...and please be quiet"),
            Some("CONTROL:INTERRUPT")
        );
        assert_eq!(mode.command("Jenny stop"), Some("CONTROL:INTERRUPT"));
        assert_eq!(
            mode.command("...the dealer drew chill out"),
            Some("CONTROL:END")
        );
        // Embedded single word "stop" inside a long echoed sentence must NOT self-interrupt!
        assert_eq!(mode.command("click the red button to stop"), None);
        assert!(!mode.accepts_turn());
        assert_eq!(mode.command("Go to sleep"), Some("CONTROL:SLEEP"));
        assert_eq!(mode, Mode::Waiting);
        for mut mode in [Mode::Waiting, Mode::Listening, Mode::Commands] {
            for phrase in [
                "Stop listening!",
                "Chill out!",
                "Enough!",
                "That's enough.",
                "She'll out.",
            ] {
                let mut m = mode;
                assert_eq!(m.command(phrase), Some("CONTROL:END"), "{phrase}");
                assert_eq!(m, Mode::Waiting, "soft end must keep standby alive: {phrase}");
            }
            assert_eq!(mode.command("Mute mic!"), Some("CONTROL:MUTE"));
            assert_eq!(mode.command("Turn off the mic."), Some("CONTROL:MUTE"));
        }
        for phrase in [
            "Okay, chill out please.",
            "Alright, stop listening.",
            "Okay that's enough.",
            "Chillout",
            "Soft listening.",
            "Erm, stop voice mate.",
            "Cheers, all done.",
        ] {
            let mut listen = Mode::Listening;
            assert_eq!(listen.command(phrase), Some("CONTROL:END"), "{phrase}");
            assert_eq!(listen, Mode::Waiting);
        }
        let mut listen = Mode::Listening;
        assert_eq!(listen.command("Alright, turn off the mic."), Some("CONTROL:MUTE"));
        assert_eq!(
            strip_wake_prefix("Erm, hey guest, open my browser."),
            Some("open my browser.".to_string())
        );
        assert_eq!(
            strip_wake_prefix("Alright, hi Gestu, check the weather."),
            Some("check the weather.".to_string())
        );
        assert_eq!(
            crate::interruption_remainder("Alright, hang on a sec, change that."),
            Some("change that.")
        );
        assert_eq!(listen.command("Is that enough detail?"), None);
        assert_eq!(listen.command("I had enough coffee."), None);
        assert_eq!(listen.command("Let's chill out after we finish this game."), None);
        assert_eq!(Mode::Once.command("go to sleep"), None);

        // One-breath wake prefix stripping (works at start of phrase, rejects ambient mid-sentence).
        assert_eq!(
            strip_wake_prefix("Hey G, check my downloads folder."),
            Some("check my downloads folder.".to_string())
        );
        assert_eq!(
            strip_wake_prefix("One more thing, summarize the logs."),
            Some("summarize the logs.".to_string())
        );
        assert_eq!(
            strip_wake_prefix("Hey Agent! Run the tests now."),
            Some("Run the tests now.".to_string())
        );
        assert_eq!(strip_wake_prefix("They said hey gestu yesterday."), None);
        assert_eq!(strip_wake_prefix("Hey G"), None);
    }

    #[test]
    fn stop_dictating_and_narration_interrupts_work_in_commands_and_listening() {
        let phrases = [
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
        ];
        for phrase in phrases {
            assert_eq!(control(phrase), Some(Control::Interrupt), "{phrase}");
            let mut commands = Mode::Commands;
            assert_eq!(
                commands.command(phrase),
                Some("CONTROL:INTERRUPT"),
                "Mode::Commands should interrupt on {phrase}"
            );
            let mut listening = Mode::Listening;
            assert_eq!(
                listening.command(phrase),
                Some("CONTROL:INTERRUPT"),
                "Mode::Listening should interrupt on {phrase}"
            );
            // Standby must not false-wake on ambient interrupt phrases.
            let mut waiting = Mode::Waiting;
            assert_eq!(waiting.command(phrase), Some(""), "Waiting ignores {phrase}");
            assert_eq!(waiting, Mode::Waiting);
        }
        // Trailing 4-word interrupt after speaker echo in Mode::Commands must still fire.
        let mut commands = Mode::Commands;
        assert_eq!(
            commands.command("the file is ready stop dictating to me"),
            Some("CONTROL:INTERRUPT")
        );
        assert_eq!(
            commands.command("opening the browser stop talking to me"),
            Some("CONTROL:INTERRUPT")
        );
        // Filler-wrapped narration stops in Mode::Listening also interrupt cleanly.
        let mut listening = Mode::Listening;
        assert_eq!(
            listening.command("Okay, stop dictating please."),
            Some("CONTROL:INTERRUPT")
        );
        assert_eq!(
            listening.command("Hey Gestu, stop talking to me."),
            Some("CONTROL:INTERRUPT")
        );
    }

    #[test]
    fn resume_command_always_wakes_listening_from_every_persistent_mode() {
        let t0 = Instant::now();
        for start_mode in [Mode::Commands, Mode::Idle, Mode::Waiting, Mode::Listening] {
            let mut ctrl = SessionControl::new(start_mode);
            let effect = ctrl.on_parent_command(ParentCommand::Resume(t0));
            assert_eq!(effect.emit, None);
            assert!(!effect.exit);
            assert!(
                ctrl.resume.is_some(),
                "RESUME must be accepted in {start_mode:?}"
            );
            // Packets captured before `when` wait cleanly; packets at/after `when` emit AWAKE.
            if let Some(earlier) = t0.checked_sub(Duration::from_millis(10)) {
                assert_eq!(ctrl.poll_resume(earlier), None);
            }
            let woke = ctrl
                .poll_resume(t0 + Duration::from_millis(10))
                .expect("RESUME must emit CONTROL:AWAKE");
            assert_eq!(woke.emit, Some("CONTROL:AWAKE"));
            assert!(woke.reset_audio);
            assert!(!woke.exit);
            assert_eq!(ctrl.mode, Mode::Listening);
            assert!(ctrl.resume.is_none());
        }

        // When a verified cue kept cue audio, RESUME preserves audio buffers while waking.
        let mut ctrl = SessionControl::new(Mode::Commands);
        ctrl.interrupted_at = Some(t0);
        ctrl.keep_cue_audio = true;
        ctrl.on_parent_command(ParentCommand::Resume(t0 + Duration::from_millis(50)));
        let woke = ctrl.poll_resume(t0 + Duration::from_millis(10)).unwrap();
        assert_eq!(woke.emit, Some("CONTROL:AWAKE"));
        assert!(!woke.reset_audio);
        assert_eq!(ctrl.mode, Mode::Listening);
    }

    #[test]
    fn soft_end_keeps_worker_alive_in_waiting_while_hard_mute_exits() {
        for start_mode in [Mode::Listening, Mode::Commands] {
            for phrase in ["Chill out", "Stop listening", "That's enough", "All done"] {
                let mut ctrl = SessionControl::new(start_mode);
                let effect = ctrl
                    .apply_command(phrase)
                    .expect("soft end must match command");
                assert_eq!(effect.emit, Some("CONTROL:END"));
                assert!(
                    !effect.exit,
                    "soft end '{phrase}' must NOT kill the worker process"
                );
                assert_eq!(ctrl.mode, Mode::Waiting);

                // Hotword immediately wakes the same warm worker with zero restart.
                let wake = ctrl
                    .apply_command("Hey Gestu")
                    .expect("hotword must wake immediately after soft end");
                assert_eq!(wake.emit, Some("CONTROL:AWAKE"));
                assert!(!wake.exit);
                assert_eq!(ctrl.mode, Mode::Listening);
            }
        }

        // Parent SLEEP command also transitions warmly into Mode::Waiting without exiting.
        let mut ctrl = SessionControl::new(Mode::Listening);
        let sleep = ctrl.on_parent_command(ParentCommand::EnterStandby);
        assert_eq!(sleep.emit, Some("CONTROL:SLEEP"));
        assert!(sleep.reset_audio);
        assert!(!sleep.exit);
        assert_eq!(ctrl.mode, Mode::Waiting);

        // Hard mic mute phrases still exit the worker cleanly.
        for phrase in [
            "Mute mic",
            "Mute the mic",
            "Mute microphone",
            "Turn off mic",
            "Turn off the mic",
            "Turn off voice",
            "Switch off voice",
            "Shut off voice",
        ] {
            let mut ctrl = SessionControl::new(Mode::Listening);
            let mute = ctrl.apply_command(phrase).expect("hard mute must match");
            assert_eq!(mute.emit, Some("CONTROL:MUTE"), "{phrase}");
            assert!(mute.exit, "hard mute '{phrase}' must exit worker");
        }
    }
}
