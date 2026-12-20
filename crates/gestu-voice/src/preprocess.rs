//! Microphone signal conditioning and offline transcript hygiene for accurate speech recognition.
//!
//! Fixes the most common causes of poor desktop STT accuracy:
//! 1. DC bias and low-frequency fan/HVAC/desk rumble (< 80 Hz)
//! 2. Quiet wireless/USB headset levels (adaptive RMS AGC with soft-knee peak limiter)
//! 3. Long leading/trailing dead air that causes Whisper hallucinations
//! 4. Long (> 26 s) utterances cut into clean low-energy boundaries instead of skipping Whisper
//! 5. Known Whisper non-speech bracket tags and dead-air hallucination phrases

/// First-order high-pass filter (~80 Hz cutoff) that removes DC offset, mic pops, and fan hum
/// without coloring speech formants (fundamental voice pitch starts around 85-255 Hz).
#[derive(Debug, Clone)]
pub struct HighPassFilter {
    alpha: f32,
    prev_in: f32,
    prev_out: f32,
}

impl HighPassFilter {
    pub fn new(sample_rate: i32, cutoff_hz: f32) -> Self {
        let sr = (sample_rate.max(8_000)) as f32;
        let rc = 1.0 / (2.0 * std::f32::consts::PI * cutoff_hz.max(20.0));
        let dt = 1.0 / sr;
        let alpha = rc / (rc + dt);
        Self {
            alpha,
            prev_in: 0.0,
            prev_out: 0.0,
        }
    }

    pub fn process_in_place(&mut self, samples: &mut [f32]) {
        let a = self.alpha;
        let mut prev_in = self.prev_in;
        let mut prev_out = self.prev_out;
        for s in samples.iter_mut() {
            let x = if s.is_finite() { *s } else { 0.0 };
            let y = a * (prev_out + x - prev_in);
            prev_in = x;
            prev_out = y;
            *s = y.clamp(-1.0, 1.0);
        }
        self.prev_in = prev_in;
        self.prev_out = prev_out;
    }
}

/// Real-time adaptive auto-gain control (AGC) with soft-knee limiter.
/// Gently boosts quiet headset/USB microphones (targeting ~-18 dBFS RMS) only when
/// signal rises above the tracked ambient noise floor, so BOTH streaming Zipformer
/// (hotwords & live partials) and Whisper/Parakeet hear crisp speech without amplifying
/// room hum or clipping loud words.
#[derive(Debug, Clone)]
pub struct StreamingAgc {
    noise_floor: f32,
    gain: f32,
}

impl Default for StreamingAgc {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamingAgc {
    pub fn new() -> Self {
        Self {
            noise_floor: 0.003,
            gain: 1.0,
        }
    }

    pub fn process_in_place(&mut self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }
        let level = rms(samples);
        let peak = samples.iter().fold(0.0f32, |m, &s| m.max(s.abs()));

        // Only update ambient noise floor when the packet is not clearly louder than noise.
        if level < self.noise_floor * 2.2 {
            self.noise_floor = (self.noise_floor * 0.96 + level * 0.04).clamp(0.0008, 0.035);
        }

        let speech_like = level > (self.noise_floor * 2.5).max(0.0035);
        let desired_gain = if speech_like && peak > 1e-4 {
            let target_rms = 0.12f32; // ~ -18 dBFS
            let by_rms = (target_rms / level).clamp(0.6, 4.5);
            let by_peak = 0.88 / peak;
            by_rms.min(by_peak).max(0.6)
        } else {
            // Drift slowly back toward unity during silence so noise floor isn't pumped.
            1.0 + (self.gain - 1.0) * 0.985
        };

        // Fast attack when reducing gain (prevent clipping), smooth attack/release when boosting.
        let alpha = if desired_gain < self.gain { 0.45 } else { 0.12 };
        self.gain = (self.gain * (1.0 - alpha) + desired_gain * alpha).clamp(0.6, 4.5);

        let g = self.gain;
        for s in samples.iter_mut() {
            let v = *s * g;
            let a = v.abs();
            *s = if a > 0.85 {
                v.signum() * (0.85 + 0.14 * ((a - 0.85) / 0.35).tanh())
            } else {
                v
            };
        }
    }
}

/// Computes root-mean-square energy of `samples`.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Trims excessive leading/trailing silence (keeping ~250 ms lead and ~350 ms tail margin)
/// and applies gentle RMS auto-gain normalization + soft peak limiting so quiet microphones
/// reach optimal speech loudness (~-17 dBFS RMS) without amplifying pure room noise.
pub fn trim_and_normalize_speech(samples: &[f32], rate: i32) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let sr = rate.max(8_000) as usize;
    let win = (sr / 50).max(1); // 20 ms analysis frames
    let mut frame_rms: Vec<f32> = samples.chunks(win).map(rms).collect();
    if frame_rms.is_empty() {
        return samples.to_vec();
    }

    let mut sorted = frame_rms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let p15 = sorted[(sorted.len() * 15 / 100).min(sorted.len() - 1)];
    let p95 = sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)];
    let noise_floor = p15.clamp(0.001, 0.04);
    let speech_thresh = (noise_floor * 2.8).max(0.007).min(p95 * 0.55);

    let first_frame = frame_rms.iter().position(|&e| e >= speech_thresh);
    let last_frame = frame_rms.iter().rposition(|&e| e >= speech_thresh);

    let (start_sample, end_sample) = match (first_frame, last_frame) {
        (Some(f), Some(l)) if f <= l => {
            let lead = sr / 4; // 250 ms lead-in preserves unvoiced onset consonants
            let trail = (sr * 35) / 100; // 350 ms tail preserves final stops/fricatives
            let start = (f * win).saturating_sub(lead);
            let end = ((l + 1) * win + trail).min(samples.len());
            (start, end)
        }
        _ => (0, samples.len()),
    };

    let slice = &samples[start_sample..end_sample];
    // Re-measure active speech RMS inside the trimmed span.
    let active_energies: Vec<f32> = frame_rms
        .drain(..)
        .filter(|&e| e >= speech_thresh)
        .collect();
    let active_rms = if active_energies.is_empty() {
        rms(slice)
    } else {
        let sum_sq: f64 = active_energies
            .iter()
            .map(|&e| (e as f64) * (e as f64))
            .sum();
        (sum_sq / active_energies.len() as f64).sqrt() as f32
    };

    let peak = slice.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    // Only apply gain boost when genuine speech signal exists above near-silence.
    let gain = if active_rms >= 0.003 && peak > 0.006 {
        let target_rms = 0.14f32; // ~ -17 dBFS
        let by_rms = (target_rms / active_rms).clamp(0.5, 8.0);
        let by_peak = 0.92 / peak;
        by_rms.min(by_peak).max(0.5)
    } else {
        1.0
    };

    slice
        .iter()
        .map(|&s| {
            let v = s * gain;
            // Gentle soft-knee limiter above 0.85 prevents digital clipping distortion.
            let a = v.abs();
            if a > 0.85 {
                v.signum() * (0.85 + 0.14 * ((a - 0.85) / 0.35).tanh())
            } else {
                v
            }
        })
        .collect()
}

/// Splits long speech recordings into clean chunks of at most `max_chunk_secs` by finding
/// the quietest pause window near each chunk boundary (with 150 ms overlap).
pub fn split_speech_chunks(samples: &[f32], rate: i32, max_chunk_secs: usize) -> Vec<&[f32]> {
    if samples.is_empty() {
        return Vec::new();
    }
    let sr = rate.max(8_000) as usize;
    let max_len = sr.saturating_mul(max_chunk_secs.max(10));
    if samples.len() <= max_len {
        return vec![samples];
    }

    let win = (sr / 10).max(1); // 100 ms energy search window
    let overlap = (sr * 15) / 100; // 150 ms overlap preserves words near cuts
    let mut chunks = Vec::new();
    let mut start = 0usize;

    while start < samples.len() {
        if samples.len() - start <= max_len {
            chunks.push(&samples[start..]);
            break;
        }
        let hard_end = start + max_len;
        let search_start = hard_end.saturating_sub(sr * 5).max(start + sr * 4);
        let mut best_cut = hard_end;
        let mut best_energy = f32::MAX;
        let mut pos = search_start;
        while pos + win <= hard_end {
            let e = rms(&samples[pos..pos + win]);
            if e < best_energy {
                best_energy = e;
                best_cut = pos + win / 2;
            }
            pos += win / 2;
        }
        chunks.push(&samples[start..best_cut]);
        let next_start = best_cut.saturating_sub(overlap);
        if next_start <= start {
            start = best_cut;
        } else {
            start = next_start;
        }
    }
    chunks
}

/// Strips Whisper non-speech bracket annotations (`[BLANK_AUDIO]`, `(music)`, `♪`) and
/// protects against dead-air Whisper hallucinations when they strongly contradict the
/// streaming recognizer.
pub fn clean_offline_transcript(raw: &str, streaming_partial: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '[' || c == '(' {
            let close = if c == '[' { ']' } else { ')' };
            let mut inner = String::new();
            let mut closed = false;
            for next in chars.by_ref() {
                if next == close {
                    closed = true;
                    break;
                }
                inner.push(next);
            }
            if closed && is_nonspeech_tag(&inner) {
                out.push(' ');
            } else {
                out.push(c);
                out.push_str(&inner);
                if closed {
                    out.push(close);
                }
            }
        } else if matches!(c, '♪' | '♫' | '🎵' | '🎶') {
            out.push(' ');
        } else {
            out.push(c);
        }
    }

    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return format_partial_fallback(streaming_partial);
    }

    if is_known_whisper_hallucination(&cleaned) {
        let partial_norm = normalize_words(streaming_partial);
        let cleaned_norm = normalize_words(&cleaned);
        let partial_words: Vec<&str> = partial_norm.split_whitespace().collect();
        if partial_words.is_empty() {
            return String::new();
        }
        let overlap = partial_words
            .iter()
            .any(|w| w.len() >= 3 && cleaned_norm.contains(w));
        if !overlap && partial_words.len() >= 2 {
            return format_partial_fallback(streaming_partial);
        }
    }
    cleaned
}

fn is_nonspeech_tag(inner: &str) -> bool {
    let low = inner.trim().to_ascii_lowercase();
    if low.is_empty() {
        return true;
    }
    matches!(
        low.as_str(),
        "blank_audio"
            | "blank audio"
            | "silence"
            | "music"
            | "music playing"
            | "applause"
            | "laughter"
            | "laughs"
            | "sigh"
            | "sighs"
            | "cough"
            | "coughs"
            | "inaudible"
            | "no audio"
            | "background noise"
            | "static"
            | "clicking"
            | "beeping"
            | "breathing"
            | "cheering"
            | "footsteps"
    ) || low.contains("blank_audio")
        || low.contains("music")
        || low.contains("applause")
}

fn is_known_whisper_hallucination(text: &str) -> bool {
    let norm = normalize_words(text);
    matches!(
        norm.as_str(),
        "thank you"
            | "thanks"
            | "thank you very much"
            | "thank you for watching"
            | "thanks for watching"
            | "please subscribe"
            | "like and subscribe"
            | "subtitles by the amara org community"
            | "you"
            | "bye"
            | "goodbye"
            | "see you next time"
            | "mbc news"
    ) || norm.starts_with("subtitles by ")
        || norm.starts_with("transcribed by ")
}

fn normalize_words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Converts an ALL-CAPS Zipformer streaming partial into readable sentence case when used
/// as an emergency fallback.
fn format_partial_fallback(partial: &str) -> String {
    let trimmed = partial.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.is_empty() {
        return String::new();
    }
    let all_upper = trimmed
        .chars()
        .filter(|c| c.is_alphabetic())
        .all(|c| c.is_uppercase());
    if !all_upper {
        return trimmed;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_pass_removes_dc_offset_while_preserving_voice_band() {
        let sr = 16_000;
        let mut buf: Vec<f32> = (0..sr)
            .map(|i| {
                let t = i as f32 / sr as f32;
                0.35 + 0.15 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
            })
            .collect();
        let mut hp = HighPassFilter::new(sr, 80.0);
        hp.process_in_place(&mut buf);
        // After settling (~100ms), mean should be near 0 while 440Hz tone remains strong.
        let settled = &buf[(sr as usize) / 4..];
        let mean: f32 = settled.iter().sum::<f32>() / settled.len() as f32;
        assert!(mean.abs() < 0.01, "DC mean remained {mean}");
        let level = rms(settled);
        assert!(level > 0.08, "440Hz signal attenuated too much: {level}");
    }

    #[test]
    fn trim_and_normalize_cuts_leading_silence_and_boosts_quiet_mic() {
        let sr = 16_000;
        // 8s of quiet room noise + 1.5s of quiet speech (0.025 peak) + 3s trailing silence.
        let mut samples = vec![0.0005f32; sr * 8];
        for i in 0..(sr * 3 / 2) {
            let t = i as f32 / sr as f32;
            samples.push(0.025 * (2.0 * std::f32::consts::PI * 300.0 * t).sin());
        }
        samples.extend(vec![0.0005f32; sr * 3]);

        let out = trim_and_normalize_speech(&samples, sr as i32);
        // Trimmed length should be ~1.5s + 0.25s lead + 0.35s trail (~2.1s), far below 12.5s!
        assert!(
            out.len() < sr * 3 && out.len() > sr * 3 / 2,
            "unexpected trimmed len: {} samples",
            out.len()
        );
        let peak = out.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            peak > 0.10 && peak <= 0.99,
            "expected boosted peak, got {peak}"
        );
    }

    #[test]
    fn split_speech_chunks_handles_long_turns_without_dropping_audio() {
        let sr = 16_000;
        let mut audio = vec![0.1f32; sr * 40];
        // Place a quiet pause around 23.0s
        for s in &mut audio[(sr * 23)..(sr * 23 + sr / 2)] {
            *s = 0.001;
        }
        let chunks = split_speech_chunks(&audio, sr as i32, 26);
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].len() <= sr * 26);
        assert!(chunks[1].len() <= sr * 26);
    }

    #[test]
    fn transcript_hygiene_strips_tags_and_blocks_contradictory_hallucinations() {
        assert_eq!(
            clean_offline_transcript("[BLANK_AUDIO] Hello there (music)", "HELLO THERE"),
            "Hello there"
        );
        // Contradictory Whisper hallucination falls back to formatted partial.
        assert_eq!(
            clean_offline_transcript("Thanks for watching.", "OPEN THE SETTINGS FILE"),
            "Open the settings file"
        );
        // Genuine "Thank you" that matches what Zipformer heard is preserved.
        assert_eq!(
            clean_offline_transcript("Thank you.", "THANK YOU"),
            "Thank you."
        );
    }

    #[test]
    fn streaming_agc_boosts_quiet_speech_without_pumping_silence() {
        let mut agc = StreamingAgc::new();
        // Feed 0.5s of quiet room noise (~0.001 RMS) -> gain should stay near 1.0
        for _ in 0..50 {
            let mut noise = vec![0.001f32; 160];
            agc.process_in_place(&mut noise);
        }
        assert!(agc.gain <= 1.25, "noise pumped gain to {}", agc.gain);

        // Feed 0.5s of quiet headset speech (~0.02 RMS sine) -> gain should rise cleanly
        let mut last_rms = 0.0;
        for blk in 0..50 {
            let mut speech: Vec<f32> = (0..160)
                .map(|i| {
                    let t = (blk * 160 + i) as f32 / 16_000.0;
                    0.028 * (2.0 * std::f32::consts::PI * 300.0 * t).sin()
                })
                .collect();
            agc.process_in_place(&mut speech);
            last_rms = rms(&speech);
        }
        assert!(
            last_rms > 0.055 && last_rms < 0.25,
            "expected boosted speech RMS in 0.055..0.25, got {last_rms}"
        );
    }
}
