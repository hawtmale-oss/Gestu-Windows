use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gestu_tools::powershell::encode_powershell_utf16le;
use gestu_tools::registry::AttachToJobFn;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};

use crate::tray::escape_xml;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct ActiveSpeech {
    id: u64,
    child: Child,
}

/// Native Windows Text-to-Speech controller backed by `System.Speech.Synthesis.SpeechSynthesizer`
/// in a hidden PowerShell helper (`CREATE_NO_WINDOW`, `kill_on_drop(true)`, optional JobObject attach).
///
/// Speech payloads are sanitized via [`sanitize_for_speech`] and streamed over `stdin` (`Stdio::piped()`)
/// so arbitrarily long replies never hit Windows' 32,767-character command-line length limit.
pub struct WindowsTts {
    active: Arc<Mutex<Option<ActiveSpeech>>>,
    speaking: Arc<AtomicBool>,
    next_id: AtomicU64,
    attach_child_pid: Option<AttachToJobFn>,
}

impl Default for WindowsTts {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsTts {
    pub fn new() -> Self {
        Self {
            active: Arc::new(Mutex::new(None)),
            speaking: Arc::new(AtomicBool::new(false)),
            next_id: AtomicU64::new(1),
            attach_child_pid: None,
        }
    }

    pub fn with_attach_child_pid(mut self, attach: AttachToJobFn) -> Self {
        self.attach_child_pid = Some(attach);
        self
    }

    pub fn with_optional_attach_child_pid(mut self, attach: Option<AttachToJobFn>) -> Self {
        self.attach_child_pid = attach;
        self
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::SeqCst)
    }

    /// Stops any in-flight speech synthesis immediately.
    pub fn stop(&self) {
        self.speaking.store(false, Ordering::SeqCst);
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut speech) = guard.take() {
            let _ = speech.child.start_kill();
        }
    }

    /// Speaks `text` asynchronously using Windows `SpeechSynthesizer`.
    /// `rate` is a speed multiplier in `0.5..=2.0` (1.0 = normal); `pitch` is `0.5..=2.0` (1.0 = normal).
    pub async fn speak(
        &self,
        text: &str,
        voice: Option<&str>,
        rate: f32,
        pitch: f32,
    ) -> Result<(), String> {
        let sanitized = sanitize_for_speech(text);
        if sanitized.is_empty() {
            return Err("Text to speak is empty".to_string());
        }

        // Stop any previous speech before starting the new utterance.
        self.stop();

        let payload = build_tts_stdin_payload(&sanitized, pitch);
        let script = build_tts_speak_script(voice, rate, pitch);
        let encoded = encode_powershell_utf16le(&script);

        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Windows TTS helper: {e}"))?;
        if let Some(pid) = child.id()
            && let Some(attach) = &self.attach_child_pid
        {
            attach(pid);
        }

        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                let _ = stdin.write_all(payload.as_bytes()).await;
                let _ = stdin.shutdown().await;
            });
        }

        let speech_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ActiveSpeech {
                id: speech_id,
                child,
            });
        }
        self.speaking.store(true, Ordering::SeqCst);

        // Background exit watcher: polls `try_wait` briefly without holding the mutex across `.await`
        // so `stop()` and `Drop` can terminate immediately with zero lock contention.
        let active_ref = self.active.clone();
        let speaking_ref = self.speaking.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(40)).await;
                let mut guard = active_ref.lock().unwrap_or_else(|e| e.into_inner());
                let Some(slot) = guard.as_mut() else {
                    break;
                };
                if slot.id != speech_id {
                    break;
                }
                match slot.child.try_wait() {
                    Ok(Some(_)) | Err(_) => {
                        guard.take();
                        speaking_ref.store(false, Ordering::SeqCst);
                        break;
                    }
                    Ok(None) => {}
                }
            }
        });

        Ok(())
    }

    /// Queries enabled Windows SAPI voices installed on the machine.
    pub async fn list_voices(&self) -> Result<Vec<String>, String> {
        let script = build_tts_list_voices_script();
        let encoded = encode_powershell_utf16le(script);

        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Windows TTS voice query: {e}"))?;
        if let Some(pid) = child.id()
            && let Some(attach) = &self.attach_child_pid
        {
            attach(pid);
        }

        let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
            .await
            .map_err(|_| "Timed out querying Windows TTS voices".to_string())?
            .map_err(|e| format!("Windows TTS voice query failed: {e}"))?;

        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "Windows TTS voice query returned non-zero status".to_string()
            } else {
                err
            });
        }

        let voices = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        Ok(voices)
    }
}

impl Drop for WindowsTts {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Strips interactive UI/widget/art fences (`gestu-ui`, `gestu-widget`, `gestu-art`), generic
/// fenced code blocks, markdown link URLs, emphasis/heading/list markers, and collapses whitespace
/// so Windows SAPI speaks clean natural prose.
pub fn sanitize_for_speech(text: &str) -> String {
    let mut kept_lines = Vec::new();
    let mut in_fence: Option<(char, usize)> = None;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if let Some((fence_ch, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_ch, fence_len) {
                in_fence = None;
            }
            continue;
        }
        if let Some((fence_ch, fence_len)) = detect_opening_fence(trimmed) {
            // Single-line fenced block (e.g. ```gestu-ui {...} ```): skip line without entering block.
            let after_open = &trimmed[fence_len..];
            let closing_seq: String = std::iter::repeat_n(fence_ch, fence_len).collect();
            if after_open.trim_end().ends_with(&closing_seq)
                && after_open.trim().len() >= fence_len
            {
                continue;
            }
            in_fence = Some((fence_ch, fence_len));
            continue;
        }

        if is_horizontal_rule(trimmed) {
            continue;
        }

        let cleaned = clean_markdown_line(trimmed);
        if !cleaned.is_empty() {
            kept_lines.push(cleaned);
        }
    }

    let joined = kept_lines.join(" ");
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn detect_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

fn is_closing_fence(trimmed: &str, fence_ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let non_ws: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if non_ws.len() < 3 {
        return false;
    }
    let first = non_ws[0];
    matches!(first, '-' | '*' | '_') && non_ws.iter().all(|&c| c == first)
}

fn clean_markdown_line(line: &str) -> String {
    // Strip leading blockquote '>' markers
    let mut s = line;
    while let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
    }

    // Strip ATX headings (# .. ###### followed by space or end)
    let hash_count = s.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hash_count) {
        let after = &s[hash_count..];
        if after.is_empty() || after.starts_with(char::is_whitespace) {
            s = after.trim_start().trim_end_matches('#').trim_end();
        }
    }

    // Strip unordered list bullets (-, *, +)
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
    {
        s = rest.trim_start();
    }

    // Strip markdown images ![alt](url) and links [label](url) -> keep label/alt only
    let no_links = strip_markdown_links(s);
    // Strip inline code backticks while preserving readable text inside
    let no_ticks = no_links.replace('`', "");
    // Strip emphasis/strikethrough markers
    strip_emphasis_markers(&no_ticks)
}

fn strip_markdown_links(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < n {
        let is_image = chars[i] == '!' && i + 1 < n && chars[i + 1] == '[';
        if is_image || chars[i] == '[' {
            let label_start = if is_image { i + 2 } else { i + 1 };
            if let Some(close_bracket) = find_matching_char(&chars, label_start, '[', ']')
                && close_bracket + 1 < n
                && chars[close_bracket + 1] == '('
                && let Some(close_paren) = find_matching_char(&chars, close_bracket + 2, '(', ')')
            {
                let label: String = chars[label_start..close_bracket].iter().collect();
                out.push_str(label.trim());
                i = close_paren + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    out
}

fn find_matching_char(chars: &[char], start: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = start;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if chars[i] == open {
            depth += 1;
        } else if chars[i] == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn strip_emphasis_markers(input: &str) -> String {
    let cleaned = input
        .replace("***", "")
        .replace("**", "")
        .replace("~~", "")
        .replace("__", "");

    // Remove single '*' everywhere and single '_' only at word boundaries (preserve snake_case)
    let chars: Vec<char> = cleaned.chars().collect();
    let mut out = String::with_capacity(cleaned.len());
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '*' {
            continue;
        }
        if ch == '_' {
            let prev_alnum = idx > 0 && chars[idx - 1].is_alphanumeric();
            let next_alnum = idx + 1 < chars.len() && chars[idx + 1].is_alphanumeric();
            if !(prev_alnum && next_alnum) {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// Maps a normalized speed multiplier (`0.5..=2.0`, default `1.0`) to SAPI `SpeechSynthesizer.Rate`
/// (`-10..=10`).
pub fn speed_to_sapi_rate(speed: f32) -> i32 {
    let clamped = if speed.is_finite() {
        speed.clamp(0.5, 2.0)
    } else {
        1.0
    };
    if clamped >= 1.0 {
        ((clamped - 1.0) * 10.0).round() as i32
    } else {
        ((clamped - 1.0) * 20.0).round() as i32
    }
    .clamp(-10, 10)
}

/// Maps a normalized pitch multiplier (`0.5..=2.0`, default `1.0`) to an SSML relative percentage
/// delta (e.g., `1.0` -> `0`, `1.2` -> `+20%`, `0.8` -> `-20%`).
pub fn pitch_to_ssml_percent(pitch: f32) -> i32 {
    let clamped = if pitch.is_finite() {
        pitch.clamp(0.5, 2.0)
    } else {
        1.0
    };
    (((clamped - 1.0) * 50.0).round() as i32).clamp(-50, 50)
}

/// Builds the UTF-8 payload written to the TTS PowerShell helper's `stdin`.
/// Plain text when pitch is default (`1.0`); XML-escaped SSML `<speak><prosody>` otherwise.
pub(crate) fn build_tts_stdin_payload(sanitized_text: &str, pitch: f32) -> String {
    let pitch_pct = pitch_to_ssml_percent(pitch);
    if pitch_pct == 0 {
        sanitized_text.to_string()
    } else {
        let escaped_xml = escape_xml(sanitized_text);
        let pitch_attr = if pitch_pct >= 0 {
            format!("+{pitch_pct}%")
        } else {
            format!("{pitch_pct}%")
        };
        format!(
            "<speak version=\"1.0\" xmlns=\"http://www.w3.org/2001/10/synthesis\" xml:lang=\"en-US\"><prosody pitch=\"{pitch_attr}\">{escaped_xml}</prosody></speak>"
        )
    }
}

/// Builds the constant-size PowerShell TTS script that reads UTF-8 text from `stdin` instead of
/// embedding the utterance into `-EncodedCommand` (preventing 32K command-line length failures).
pub(crate) fn build_tts_speak_script(voice: Option<&str>, rate: f32, pitch: f32) -> String {
    let sapi_rate = speed_to_sapi_rate(rate);
    let pitch_pct = pitch_to_ssml_percent(pitch);
    let voice_stmt = voice
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| {
            let escaped_voice = v.replace('\'', "''");
            format!("try {{ $synth.SelectVoice('{escaped_voice}') }} catch {{}}; ")
        })
        .unwrap_or_default();

    let speak_stmt = if pitch_pct == 0 {
        "$synth.Speak($payload)"
    } else {
        "$synth.SpeakSsml($payload)"
    };

    format!(
        "$ProgressPreference = 'SilentlyContinue'; \
         Add-Type -AssemblyName System.Speech; \
         $sr = New-Object System.IO.StreamReader([Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8); \
         $payload = $sr.ReadToEnd(); \
         $sr.Dispose(); \
         if ([string]::IsNullOrWhiteSpace($payload)) {{ exit 0 }}; \
         $synth = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
         $synth.Rate = {sapi_rate}; \
         {voice_stmt}\
         {speak_stmt}; \
         $synth.Dispose()"
    )
}

pub(crate) fn build_tts_list_voices_script() -> &'static str {
    "Add-Type -AssemblyName System.Speech; \
     $synth = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
     $synth.GetInstalledVoices() | Where-Object { $_.Enabled } | ForEach-Object { $_.VoiceInfo.Name }; \
     $synth.Dispose()"
}
