mod session;
use crate::asr_catalog::{self, SherpaAsrKind, SherpaAsrModel};
use crate::catalog::{self, SherpaModelKind, SherpaTuning};
use crate::{audio, pack::*, preprocess, store};
use sherpa_onnx::{
    GenerationConfig, OfflineRecognizer, OfflineRecognizerConfig, OfflineTts, OfflineTtsConfig,
    OnlineRecognizer, OnlineRecognizerConfig, OnlineStream,
};
use std::io::{self, Read};
use std::path::Path;

/// Parameters passed to the out-of-process Sherpa-ONNX speech worker for synthesis.
#[derive(Debug, Clone)]
pub struct SpeakOptions {
    pub selection_key: String,
    pub speed: f32,
    pub tuning: SherpaTuning,
}

impl Default for SpeakOptions {
    fn default() -> Self {
        Self {
            selection_key: catalog::default_voice().selection_key(0),
            speed: 1.0,
            tuning: SherpaTuning::default(),
        }
    }
}

/// Parameters passed to the out-of-process Sherpa-ONNX speech worker for microphone recognition.
#[derive(Debug, Clone)]
pub struct ListenOptions {
    pub device_name: Option<String>,
    pub asr_model_id: String,
    pub pause_timeout_secs: f32,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self {
            device_name: None,
            asr_model_id: asr_catalog::DEFAULT_ASR_MODEL_ID.to_string(),
            pause_timeout_secs: 1.6,
        }
    }
}

fn worker_threads() -> i32 {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4) as i32)
        .unwrap_or(2)
}

fn path(dir: &Path, name: &str) -> Option<String> {
    Some(dir.join(name).to_string_lossy().into_owned())
}

fn build_tts(root: &Path, opts: &SpeakOptions) -> Result<(OfflineTts, i32), String> {
    let selection = catalog::resolve_selection(&opts.selection_key);
    let voice = selection.voice;
    let tuning = opts.tuning.clamped();

    let (model_p, tokens_p, espeak_p, voices_p, vocoder_p) = if store::is_installed(root, voice) {
        (
            store::model_file(root, voice),
            store::tokens_file(root, voice),
            store::shared_espeak_dir(root),
            voice
                .extra_files
                .first()
                .map(|f| store::extra_file(root, voice, f)),
            voice.vocoder.map(|_| store::vocoder_file(root, voice)),
        )
    } else if voice.id == catalog::FREE_VOICE_ID && root.join(JENNY).join(MODEL).is_file() {
        let dir = root.join(JENNY);
        (
            dir.join(MODEL),
            dir.join("tokens.txt"),
            Some(dir.join("espeak-ng-data")),
            None,
            None,
        )
    } else {
        return Err(format!(
            "Voice {} is not installed. Download it in Settings → Voice & Audio first.",
            voice.display_name
        ));
    };

    let mut c = OfflineTtsConfig::default();
    let espeak_str = espeak_p.map(|p| p.to_string_lossy().into_owned());
    let model_str = Some(model_p.to_string_lossy().into_owned());
    let tokens_str = Some(tokens_p.to_string_lossy().into_owned());

    match voice.kind {
        SherpaModelKind::Vits => {
            c.model.vits.model = model_str;
            c.model.vits.tokens = tokens_str;
            c.model.vits.data_dir = espeak_str;
            #[cfg(test)]
            {
                c.model.vits.noise_scale = 0.01;
                c.model.vits.noise_scale_w = 0.01;
            }
            #[cfg(not(test))]
            {
                c.model.vits.noise_scale = tuning.noise_scale;
                c.model.vits.noise_scale_w = tuning.noise_scale_w;
            }
        }
        SherpaModelKind::Matcha => {
            c.model.matcha.acoustic_model = model_str;
            c.model.matcha.vocoder = vocoder_p.map(|p| p.to_string_lossy().into_owned());
            c.model.matcha.tokens = tokens_str;
            c.model.matcha.data_dir = espeak_str;
            c.model.matcha.noise_scale = tuning.noise_scale;
        }
        SherpaModelKind::Kokoro => {
            c.model.kokoro.model = model_str;
            c.model.kokoro.voices = voices_p.map(|p| p.to_string_lossy().into_owned());
            c.model.kokoro.tokens = tokens_str;
            c.model.kokoro.data_dir = espeak_str;
            let lang = voice.language_for_speaker(selection.speaker_index);
            if !lang.is_empty() {
                c.model.kokoro.lang = Some(lang.to_string());
            }
        }
    }

    c.model.num_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4) as i32)
        .unwrap_or(2);
    c.model.provider = Some("cpu".into());
    c.max_num_sentences = 1;
    c.silence_scale = tuning.silence_scale;

    let tts = OfflineTts::create(&c)
        .ok_or_else(|| format!("Could not load the {} voice.", voice.display_name))?;
    let max_sid = tts.num_speakers().saturating_sub(1).max(0);
    let sid = (selection.speaker_index as i32).clamp(0, max_sid);
    Ok((tts, sid))
}

fn jenny(root: &Path) -> Result<OfflineTts, String> {
    build_tts(root, &SpeakOptions::default()).map(|(tts, _)| tts)
}

fn generate_with(
    tts: &OfflineTts,
    text: &str,
    sid: i32,
    speed: f32,
    silence_scale: f32,
) -> Result<Vec<f32>, String> {
    let clamped_silence = silence_scale.clamp(SherpaTuning::SILENCE_MIN, SherpaTuning::SILENCE_MAX);
    let g = GenerationConfig {
        sid,
        speed: speed.clamp(0.5, 2.0),
        silence_scale: clamped_silence,
        ..Default::default()
    };
    let audio = tts
        .generate_with_config::<fn(&[f32], f32) -> bool>(&text.replace('\0', " "), &g, None)
        .ok_or("Sherpa-ONNX could not generate this reply.")?;
    if audio.samples().is_empty() {
        return Err("Empty speech output.".into());
    }
    Ok(smooth_phrase_samples(
        audio.samples(),
        tts.sample_rate(),
        clamped_silence,
    ))
}

#[allow(dead_code)]
fn generate(tts: &OfflineTts, text: &str, speed: f32) -> Result<Vec<f32>, String> {
    generate_with(tts, text, 0, speed, SherpaTuning::DEFAULT_SILENCE_SCALE)
}

/// Trims excessive dead-air padding, applies a gentle 6 ms fade-in/out to prevent clicks
/// between phrases, and appends a natural inter-sentence breath pause scaled by `silence_scale`.
fn smooth_phrase_samples(samples: &[f32], rate: i32, silence_scale: f32) -> Vec<f32> {
    const THRESHOLD: f32 = 0.004;
    let sr = rate.max(8_000) as usize;
    let first = samples
        .iter()
        .position(|&s| s.abs() > THRESHOLD)
        .unwrap_or(0);
    let last = samples
        .iter()
        .rposition(|&s| s.abs() > THRESHOLD)
        .map(|i| i + 1)
        .unwrap_or(samples.len());
    let pad_lead = (sr / 50).min(first); // keep ~20 ms natural onset
    let pad_trail = (sr / 25).min(samples.len().saturating_sub(last)); // keep ~40 ms tail
    let start = first.saturating_sub(pad_lead);
    let end = (last + pad_trail).min(samples.len());
    let mut out = if start < end {
        samples[start..end].to_vec()
    } else {
        samples.to_vec()
    };
    let fade = (sr * 6 / 1000).min(out.len() / 4);
    for i in 0..fade {
        let gain = (i as f32) / (fade as f32);
        out[i] *= gain;
        let tail_idx = out.len() - 1 - i;
        out[tail_idx] *= gain;
    }
    // Natural breath pause (~110 ms at 1.0x, scaled cleanly by silence_scale).
    let pause_ms = (110.0 * silence_scale).round().clamp(20.0, 280.0) as usize;
    out.extend(std::iter::repeat_n(0.0f32, sr * pause_ms / 1000));
    out
}

fn is_sentence_terminator(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['"', '\'', ')', ']']);
    if trimmed.ends_with(['!', '?']) {
        return true;
    }
    if !trimmed.ends_with('.') {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    !matches!(
        low.as_str(),
        "dr."
            | "mr."
            | "ms."
            | "mrs."
            | "prof."
            | "st."
            | "vs."
            | "etc."
            | "e.g."
            | "i.e."
            | "no."
            | "fig."
            | "inc."
            | "ltd."
    )
}

// Start playing the first sentence while subsequent sentences synthesize ahead on a pipeline.
// Splits on real sentence boundaries first, then natural clause commas/semicolons for long
// sentences, and bounds unbroken words so inference stays fast and smooth.
fn phrases(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut part = String::new();
    for word in text.split_whitespace() {
        if !part.is_empty() && part.len() + 1 + word.len() > 260 {
            if let Some(split_pos) = part
                .rfind(", ")
                .or_else(|| part.rfind("; "))
                .or_else(|| part.rfind(": "))
                && split_pos >= 60
            {
                let head = part[..=split_pos].trim().to_string();
                let tail = part[split_pos + 2..].trim().to_string();
                if !head.is_empty() {
                    result.push(head);
                }
                part = tail;
            } else {
                result.push(std::mem::take(&mut part));
            }
        }
        if !part.is_empty() {
            part.push(' ');
        }
        part.extend(word.chars().take(260));
        if part.len() >= 24 && is_sentence_terminator(word) {
            result.push(std::mem::take(&mut part));
        } else if part.len() >= 190 && word.ends_with([',', ';', ':']) {
            result.push(std::mem::take(&mut part));
        }
    }
    if !part.is_empty() {
        result.push(part);
    }
    result
        .into_iter()
        .filter(|p| p.chars().any(|c| c.is_alphanumeric()))
        .collect()
}

struct Listener {
    model: OnlineRecognizer,
    stream: OnlineStream,
    partial: String,
}
impl Listener {
    fn new(root: &Path, pause_timeout_secs: f32) -> Result<Self, String> {
        let dir = root.join(ASR);
        let mut c = OnlineRecognizerConfig::default();
        c.model_config.transducer.encoder = path(&dir, ENCODER);
        c.model_config.transducer.decoder = path(&dir, DECODER);
        c.model_config.transducer.joiner = path(&dir, JOINER);
        c.model_config.tokens = path(&dir, "tokens.txt");
        c.model_config.num_threads = worker_threads();
        c.decoding_method = Some("greedy_search".into());
        c.enable_endpoint = true;
        c.rule1_min_trailing_silence = 20.;
        c.rule2_min_trailing_silence = pause_timeout_secs.clamp(0.7, 3.5);
        c.rule3_min_utterance_length = 120.;
        let model =
            OnlineRecognizer::create(&c).ok_or("Could not load English speech recognition.")?;
        let stream = model.create_stream();
        // The encoder needs left context even if speech starts in packet one.
        // Synthetic silence fills that context without delaying the microphone.
        stream.accept_waveform(16000, &[0.; 6400]);
        Ok(Self {
            model,
            stream,
            partial: String::new(),
        })
    }

    fn reset(&mut self) {
        self.stream = self.model.create_stream();
        self.stream.accept_waveform(16000, &[0.; 6400]);
        self.partial.clear();
    }

    fn accept(&mut self, rate: i32, samples: &[f32]) -> (bool, bool) {
        self.stream.accept_waveform(rate, samples);
        let mut decoded = false;
        while self.model.is_ready(&self.stream) {
            self.model.decode(&self.stream);
            decoded = true;
        }
        if !decoded {
            return (false, false);
        }
        let mut changed = false;
        if let Some(result) = self.model.get_result(&self.stream) {
            let text = result.text.split_whitespace().collect::<Vec<_>>().join(" ");
            changed = self.partial != text;
            self.partial = text;
        }
        (changed, self.model.is_endpoint(&self.stream))
    }
}

/// Cached high-accuracy second-pass offline recognizer (Parakeet TDT or Whisper).
/// Kept alive across turns inside a persistent voice session so subsequent turns transcribe
/// immediately without reloading 160–640 MB of ONNX weights from disk.
pub(super) struct FinalRecognizer {
    model: &'static SherpaAsrModel,
    recognizer: OfflineRecognizer,
}

impl FinalRecognizer {
    pub(super) fn load(root: &Path, requested_id: &str) -> Result<Self, String> {
        let spec = asr_catalog::resolve_installed(root, requested_id)
            .ok_or("Could not locate an installed offline speech recognition model.")?;
        let dir = asr_catalog::model_dir(root, spec);
        let mut c = OfflineRecognizerConfig::default();
        match spec.kind {
            SherpaAsrKind::Whisper => {
                c.model_config.whisper.encoder = path(&dir, spec.encoder_path);
                c.model_config.whisper.decoder = path(&dir, spec.decoder_path);
                c.model_config.whisper.language = Some("en".into());
                c.model_config.whisper.task = Some("transcribe".into());
                // Critical: `OfflineWhisperModelConfig::default()` sets `tail_paddings = 0`,
                // which causes end-of-sentence cutoffs and decoder hallucinations in sherpa-onnx.
                // `-1` lets sherpa-onnx apply its standard safe tail padding.
                c.model_config.whisper.tail_paddings = -1;
            }
            SherpaAsrKind::NemoTransducer => {
                c.model_config.transducer.encoder = path(&dir, spec.encoder_path);
                c.model_config.transducer.decoder = path(&dir, spec.decoder_path);
                c.model_config.transducer.joiner = spec.joiner_path.and_then(|j| path(&dir, j));
                c.model_config.model_type = Some("nemo_transducer".into());
            }
        }
        c.model_config.tokens = path(&dir, spec.tokens_path);
        c.model_config.num_threads = worker_threads();
        c.model_config.provider = Some("cpu".into());
        c.decoding_method = Some("greedy_search".into());
        let recognizer = OfflineRecognizer::create(&c)
            .ok_or_else(|| format!("Could not load {}.", spec.display_name))?;
        Ok(Self {
            model: spec,
            recognizer,
        })
    }

    pub(super) fn transcribe(
        &self,
        partial: &str,
        rate: i32,
        samples: &[f32],
    ) -> Result<String, String> {
        if samples.is_empty() {
            return Ok(preprocess::clean_offline_transcript("", partial));
        }
        let conditioned = preprocess::trim_and_normalize_speech(samples, rate);
        if conditioned.is_empty() {
            return Ok(preprocess::clean_offline_transcript("", partial));
        }
        let chunks = preprocess::split_speech_chunks(&conditioned, rate, self.model.max_chunk_secs);
        let pad_len = (rate.max(8_000) as usize) / 4; // 250 ms clean lead/tail margin
        let mut parts: Vec<String> = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let mut padded = Vec::with_capacity(pad_len * 2 + chunk.len());
            padded.resize(pad_len, 0.0f32);
            padded.extend_from_slice(chunk);
            padded.resize(padded.len() + pad_len, 0.0f32);
            let stream = self.recognizer.create_stream();
            stream.accept_waveform(rate, &padded);
            self.recognizer.decode(&stream);
            if let Some(res) = stream.get_result() {
                let text = res.text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    parts.push(text);
                }
            }
        }
        let joined = parts.join(" ");
        Ok(preprocess::clean_offline_transcript(&joined, partial))
    }
}

// Single-shot helper kept for self-tests and `check` mode.
fn finish(root: &Path, partial: String, rate: i32, samples: &[f32]) -> Result<String, String> {
    if partial.trim().is_empty() && samples.is_empty() {
        return Ok(String::new());
    }
    let rec = FinalRecognizer::load(root, asr_catalog::DEFAULT_ASR_MODEL_ID)?;
    rec.transcribe(&partial, rate, samples)
}

/// Invoked in a separate process with piped standard handles. No network or
/// application data access is needed to listen or synthesize a turn.
pub fn run(mode: &str, root: &Path, speed: f32) -> Result<(), String> {
    run_with_options(
        mode,
        root,
        &SpeakOptions {
            speed,
            ..Default::default()
        },
    )
}

/// Extended worker entrypoint for microphone recognition with selectable input device,
/// upgraded offline ASR model (Parakeet TDT / Whisper Small / Whisper Base), and
/// configurable pause timeout.
pub fn run_listen_with_options(
    mode: &str,
    root: &Path,
    opts: &ListenOptions,
) -> Result<(), String> {
    if !ready(root) {
        return Err("Install Jenny in Settings → Voice & Audio first.".into());
    }
    match mode {
        "listen" => session::listen(root, session::SessionStart::Once, opts),
        "voice-chat" => session::listen(root, session::SessionStart::VoiceChat, opts),
        "hands-free" => session::listen(root, session::SessionStart::HandsFree, opts),
        _ => Err("Unknown listen operation.".into()),
    }
}

/// Extended worker entrypoint supporting all catalog voices (VITS, Kokoro, Matcha),
/// multi-speaker IDs, and per-voice sampling adjustments.
pub fn run_with_options(mode: &str, root: &Path, opts: &SpeakOptions) -> Result<(), String> {
    if mode != "speak" && !ready(root) {
        return Err("Install Jenny in Settings → Voice & Audio first.".into());
    }
    match mode {
        // Exercise the shipped native runtime and pack without using an audio device.
        "check" => {
            let voice = jenny(root)?;
            let rate = voice.sample_rate();
            let mut speech = vec![0.; rate as usize / 3];
            speech.extend(generate(
                &voice,
                "Hello, I'm Jenny. What are your top three priorities for today?",
                1.,
            )?);
            speech.extend(vec![0.; rate as usize * 3]);
            drop(voice);
            let mut listener = Listener::new(root, ListenOptions::default().pause_timeout_secs)?;
            let mut endpoint = false;
            for chunk in speech.chunks((rate / 50) as usize) {
                if listener.accept(rate, chunk).1 {
                    endpoint = true;
                    break;
                }
            }
            if !endpoint {
                return Err(format!(
                    "No endpoint detected (partial: {:?}).",
                    listener.partial
                ));
            }
            let text = finish(root, listener.partial, rate, &speech)?;
            println!("FINAL:{text}");
            if !text.to_lowercase().contains("priorities") {
                return Err("Check transcript did not match.".into());
            }
            Ok(())
        }
        "listen" => session::listen(root, session::SessionStart::Once, &ListenOptions::default()),
        "voice-chat" => session::listen(
            root,
            session::SessionStart::VoiceChat,
            &ListenOptions::default(),
        ),
        "hands-free" => session::listen(
            root,
            session::SessionStart::HandsFree,
            &ListenOptions::default(),
        ),
        "speak" => {
            // Initialize synthesis while the parent is waiting for the model response.
            let (tts, sid) = build_tts(root, opts)?;
            let mut text = String::new();
            io::stdin()
                .take(128 * 1024)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            if text.trim().is_empty() {
                return Ok(());
            }
            let chunks = phrases(&text);
            let silence = opts.tuning.clamped().silence_scale;
            audio::play(
                tts.sample_rate(),
                chunks
                    .iter()
                    .map(|part| generate_with(&tts, part, sid, opts.speed, silence)),
            )
        }
        _ => Err("Unknown speech operation.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speech_begins_at_sentence_boundaries_and_caps_unbroken_words() {
        let p = phrases("This is the first sentence. Here is the second.");
        assert_eq!(p, ["This is the first sentence.", "Here is the second."]);
        assert_eq!(phrases(&"z".repeat(4096))[0].len(), 260);
        // Abbreviations like Dr. or vs. must not prematurely fragment a phrase.
        let abbr = phrases("Dr. Smith compared Qwen vs. Bonsai in one smooth sentence.");
        assert_eq!(abbr.len(), 1);
    }
    #[test]
    #[ignore = "explicit verified pack and test output directory required; no microphone or speakers"]
    fn spoken_commands_start_on_the_first_audio_packet() {
        let root = std::path::PathBuf::from(std::env::var_os("GESTU_TEST_PACK").unwrap());
        let voice = jenny(&root).unwrap();
        let rate = voice.sample_rate();
        let mut listener =
            Listener::new(&root, ListenOptions::default().pause_timeout_secs).unwrap();
        for (text, event) in [
            ("Hey Gestu", "CONTROL:AWAKE"),
            ("Stop talking", "CONTROL:INTERRUPT"),
            ("Go to sleep", "CONTROL:SLEEP"),
            ("Stop listening", "CONTROL:END"),
            ("First words matter today", "FIRST WORDS"),
        ] {
            let mut speech = generate(&voice, text, 1.).unwrap();
            speech.extend(vec![0.; rate as usize * 3]);
            listener.reset();
            let mut endpoint = false;
            for samples in speech.chunks((rate / 100) as usize) {
                if listener.accept(rate, samples).1 {
                    endpoint = true;
                    break;
                }
            }
            println!("{text} => {} (endpoint {endpoint})", listener.partial);
            assert!(endpoint);
            if event.starts_with("CONTROL:") {
                session::assert_spoken_control(&listener.partial, event);
            } else {
                assert!(listener.partial.starts_with(event));
                let result = finish(&root, listener.partial.clone(), rate, &speech).unwrap();
                assert!(result.to_lowercase().starts_with("first words"), "{result}");
            }
        }
    }

    fn recognized_priority_question(text: &str) -> bool {
        // Whisper may normalize a spoken number to digits. Require the
        // surrounding words too, so "13" and unrelated phrases cannot pass.
        let words: Vec<_> = text
            .split_whitespace()
            .map(|word| word.trim_matches(|c: char| c.is_ascii_punctuation()))
            .collect();
        words
            .windows(5)
            .any(|phrase| matches!(phrase, ["top", "three" | "3", "priorities", "for", "today"]))
    }

    #[test]
    fn priority_question_accepts_the_same_number_in_words_or_digits() {
        for number in ["three", "3"] {
            let text =
                format!("hello, i'm jenny. what are your top {number} priorities for today?");
            assert!(recognized_priority_question(&text), "{text}");
        }
        for text in [
            "top 13 priorities for today",
            "top thirty-three priorities for today",
            "top 3.5 priorities for today",
            "top three priorities for tomorrow",
            "top three priorities for todayish",
        ] {
            assert!(!recognized_priority_question(text), "{text}");
        }
    }

    #[test]
    #[ignore = "explicit verified pack and test output directory required; no microphone or speakers"]
    fn jenny_round_trip() {
        let dir = std::path::PathBuf::from(std::env::var_os("GESTU_TEST_SPEECH").unwrap());
        let root = dir.join(PACK);
        if !ready(&root) {
            std::fs::create_dir_all(&root).unwrap();
            unpack_fixture(&dir, &root);
        }
        let tts = jenny(&root).unwrap();
        let rate = tts.sample_rate();
        let audio = generate(
            &tts,
            "Hello, I'm Jenny. What are your top three priorities for today?",
            1.,
        )
        .unwrap();
        assert!(audio.len() > rate as usize);
        let mut wav = hound::WavWriter::create(
            dir.join("Jenny.wav"),
            hound::WavSpec {
                channels: 1,
                sample_rate: rate as u32,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for a in &audio {
            wav.write_sample((a.clamp(-1., 1.) * 32767.) as i16)
                .unwrap();
        }
        wav.finalize().unwrap();
        drop(tts);
        let mut listener =
            Listener::new(&root, ListenOptions::default().pause_timeout_secs).unwrap();
        let mut speech = vec![0.; rate as usize / 3];
        speech.extend(audio);
        speech.extend(vec![0.; rate as usize * 3]);
        let mut partials = 0;
        let mut endpoint = false;
        for samples in speech.chunks((rate / 50) as usize) {
            let (change, end) = listener.accept(rate, samples);
            partials += usize::from(change);
            if end {
                endpoint = true;
                break;
            }
        }
        println!(
            "rate={rate} partials={partials} endpoint={endpoint} text={}",
            listener.partial
        );
        assert!(endpoint && partials >= 2);
        let text = finish(&root, listener.partial, rate, &speech)
            .unwrap()
            .to_lowercase();
        println!("Final transcript: {text}");
        assert!(recognized_priority_question(&text), "{text}");
    }
}
