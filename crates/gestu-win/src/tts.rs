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
    warm: Arc<Mutex<Option<(u64, SherpaSpeakRequest, Child)>>>,
    active: Arc<Mutex<Option<ActiveSpeech>>>,
    speaking: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    next_id: AtomicU64,
    stop_generation: Arc<AtomicU64>,
    attach_child_pid: Option<AttachToJobFn>,
}

impl Default for WindowsTts {
    fn default() -> Self {
        Self::new()
    }
}

/// Synthesis request for any Sherpa-ONNX neural voice (VITS, Kokoro, Matcha) with full
/// speaker and sampling adjustments.
#[derive(Debug, Clone, PartialEq)]
pub struct SherpaSpeakRequest {
    pub data_dir: std::path::PathBuf,
    pub selection_key: String,
    pub speed: f32,
    pub noise_scale: f32,
    pub noise_scale_w: f32,
    pub silence_scale: f32,
}

impl WindowsTts {
    pub fn new() -> Self {
        Self {
            warm: Default::default(),
            active: Arc::new(Mutex::new(None)),
            speaking: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            next_id: AtomicU64::new(1),
            stop_generation: Arc::new(AtomicU64::new(0)),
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

    pub fn take_failure(&self) -> bool {
        self.failed.swap(false, Ordering::SeqCst)
    }

    /// Stops any in-flight speech synthesis immediately, preventing any racing `speak_with_model`
    /// call from installing a stale process and ensuring a user-initiated stop is never misread as
    /// a playback failure.
    pub fn stop(&self) {
        self.warm.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.stop_playback();
    }

    pub fn stop_playback(&self) {
        self.stop_generation.fetch_add(1, Ordering::SeqCst);
        self.speaking.store(false, Ordering::SeqCst);
        self.failed.store(false, Ordering::SeqCst);
        let speech = {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(mut speech) = speech {
            let _ = speech.child.start_kill();
        }
    }

    fn sherpa_command(req: &SherpaSpeakRequest) -> Result<Command, String> {
        let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
        cmd.arg(gestu_voice::WORKER_ARG)
            .arg("speak")
            .arg(&req.data_dir)
            .arg(req.speed.to_string())
            .arg(&req.selection_key)
            .arg(req.noise_scale.to_string())
            .arg(req.noise_scale_w.to_string())
            .arg(req.silence_scale.to_string());
        Ok(cmd)
    }

    fn spawn_speaker(&self, mut cmd: Command) -> Result<Child, String> {
        cmd.kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Windows TTS helper: {e}"))?;
        if let Some(pid) = child.id()
            && let Some(attach) = &self.attach_child_pid
        {
            attach(pid);
        }
        Ok(child)
    }

    /// One silent, single-use worker. No utterance is sent before playback takes ownership.
    pub fn prewarm(&self, req: &SherpaSpeakRequest) {
        let mut slot = self.warm.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_mut()
            .is_some_and(|(_, r, c)| r == req && matches!(c.try_wait(), Ok(None)))
        {
            return;
        }
        let Ok(child) = Self::sherpa_command(req).and_then(|cmd| self.spawn_speaker(cmd)) else {
            return;
        };
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        *slot = Some((id, req.clone(), child));
        let weak = Arc::downgrade(&self.warm);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            if let Some(warm) = weak.upgrade() {
                let mut slot = warm.lock().unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_some_and(|(n, _, _)| *n == id) {
                    slot.take();
                }
            }
        });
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
        self.speak_with_model(text, voice, rate, pitch, None).await
    }

    pub async fn speak_with_model(
        &self,
        text: &str,
        voice: Option<&str>,
        rate: f32,
        pitch: f32,
        model: Option<&std::path::Path>,
    ) -> Result<(), String> {
        let sherpa = model.map(|root| SherpaSpeakRequest {
            data_dir: root.to_path_buf(),
            selection_key: gestu_voice::catalog::default_voice().selection_key(0),
            speed: rate,
            noise_scale: gestu_voice::catalog::SherpaTuning::DEFAULT_NOISE_SCALE,
            noise_scale_w: gestu_voice::catalog::SherpaTuning::DEFAULT_NOISE_SCALE_W,
            silence_scale: gestu_voice::catalog::SherpaTuning::DEFAULT_SILENCE_SCALE,
        });
        self.speak_inner(text, voice, rate, pitch, sherpa.as_ref())
            .await
    }

    pub async fn speak_with_sherpa(
        &self,
        text: &str,
        req: &SherpaSpeakRequest,
    ) -> Result<(), String> {
        self.speak_inner(text, None, req.speed, 1.0, Some(req))
            .await
    }

    async fn speak_inner(
        &self,
        text: &str,
        voice: Option<&str>,
        rate: f32,
        pitch: f32,
        sherpa: Option<&SherpaSpeakRequest>,
    ) -> Result<(), String> {
        let sanitized = sanitize_for_speech(text);
        if sanitized.is_empty() {
            return Err("Text to speak is empty".to_string());
        }

        // Stop any previous speech before starting the new utterance, then snapshot the stop
        // generation so a concurrent `stop()` while spawning kills this child cleanly.
        self.stop_playback();
        let epoch = self.stop_generation.load(Ordering::SeqCst);
        let (mut child, payload) = if let Some(req) = sherpa {
            let ready = self
                .warm
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .filter(|(_, r, _)| r == req)
                .and_then(|(_, _, mut c)| matches!(c.try_wait(), Ok(None)).then_some(c));
            let child = match ready {
                Some(c) => c,
                None => self.spawn_speaker(Self::sherpa_command(req)?)?,
            };
            (child, sanitized)
        } else {
            let encoded = encode_powershell_utf16le(&build_tts_speak_script(voice, rate, pitch));
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
            (
                self.spawn_speaker(cmd)?,
                build_tts_stdin_payload(&sanitized, pitch),
            )
        };
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                let _ = stdin.write_all(payload.as_bytes()).await;
                let _ = stdin.shutdown().await;
            });
        }

        let speech_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if self.stop_generation.load(Ordering::SeqCst) != epoch {
                let _ = child.start_kill();
                return Ok(());
            }
            *guard = Some(ActiveSpeech {
                id: speech_id,
                child,
            });
            self.failed.store(false, Ordering::SeqCst);
            self.speaking.store(true, Ordering::SeqCst);
        }
        let failed = self.failed.clone();

        // Background exit watcher: polls `try_wait` briefly without holding the mutex across `.await`
        // so `stop()` and `Drop` can terminate immediately with zero lock contention.
        let active_ref = self.active.clone();
        let speaking_ref = self.speaking.clone();
        let stop_gen_ref = self.stop_generation.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(15)).await;
                let mut guard = active_ref.lock().unwrap_or_else(|e| e.into_inner());
                let Some(slot) = guard.as_mut() else {
                    break;
                };
                if slot.id != speech_id {
                    break;
                }
                let result = slot.child.try_wait();
                match result {
                    Ok(Some(_)) | Err(_) => {
                        let user_stopped = stop_gen_ref.load(Ordering::SeqCst) != epoch;
                        if !user_stopped {
                            failed.store(
                                !matches!(result, Ok(Some(status)) if status.success()),
                                Ordering::SeqCst,
                            );
                        }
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
/// fenced code blocks, markdown link URLs, tables, emphasis/heading/list markers, and normalizes
/// choppy punctuation (`~`, `—`, `–`, `→`, `·`, bullet boundaries, common units) so TTS engines
/// (Windows SAPI and Sherpa-ONNX Jenny) speak clean natural prose.
pub fn sanitize_for_speech(text: &str) -> String {
    sanitize_internal(text, false)
}

/// Conversational speech cleaner tailored for on-device neural TTS (Sherpa-ONNX Jenny).
/// Runs everything in [`sanitize_for_speech`] plus humanizes inline code identifiers
/// (`snake_case`, `camelCase`, `::`), condenses Windows/Unix file paths to readable basenames,
/// and strips raw JSON/regex blobs so technical chat reports sound smooth and natural aloud.
pub fn prepare_conversational_speech(text: &str) -> String {
    sanitize_internal(text, true)
}

fn sanitize_internal(text: &str, humanize_code: bool) -> String {
    let mut kept_lines: Vec<String> = Vec::new();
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
            // Convert any dangling intro colon right before a skipped code block into a period.
            if let Some(prev) = kept_lines.last_mut()
                && prev.ends_with(':')
            {
                prev.pop();
                prev.push('.');
            }
            let after_open = &trimmed[fence_len..];
            let closing_seq: String = std::iter::repeat_n(fence_ch, fence_len).collect();
            if after_open.trim_end().ends_with(&closing_seq) && after_open.trim().len() >= fence_len
            {
                continue;
            }
            in_fence = Some((fence_ch, fence_len));
            continue;
        }

        if trimmed.is_empty() || is_horizontal_rule(trimmed) || is_table_separator(trimmed) {
            continue;
        }

        let is_structured_line = is_heading_or_list_line(trimmed) || is_table_row(trimmed);
        let cleaned = clean_markdown_line(trimmed, humanize_code);
        if !cleaned.is_empty() {
            let mut line_out = cleaned;
            if is_structured_line && !ends_with_speech_pause(&line_out) {
                line_out.push('.');
            }
            kept_lines.push(line_out);
        }
    }

    let joined = kept_lines.join(" ");
    let normalized = normalize_spoken_punctuation(&joined, humanize_code);
    normalized.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ends_with_speech_pause(s: &str) -> bool {
    s.trim_end().ends_with(['.', '!', '?', ':', ';', ','])
}

fn is_heading_or_list_line(trimmed: &str) -> bool {
    if trimmed.starts_with('#')
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
        || trimmed.starts_with("• ")
    {
        return true;
    }
    let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && digits <= 3 {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return true;
        }
    }
    false
}

fn is_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    trimmed
        .chars()
        .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn is_table_row(trimmed: &str) -> bool {
    trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.matches('|').count() >= 2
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

fn clean_markdown_line(line: &str, humanize_code: bool) -> String {
    // Strip leading blockquote '>' markers
    let mut s = line;
    while let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
    }

    // Markdown table row: `| Model | Speed | VRAM |` -> `Model, Speed, VRAM`
    if is_table_row(s) {
        let cells: Vec<String> = s
            .trim_matches('|')
            .split('|')
            .map(|cell| clean_inline_markdown(cell.trim(), humanize_code))
            .filter(|c| !c.is_empty())
            .collect();
        return cells.join(", ");
    }

    // Strip ATX headings (# .. ###### followed by space or end)
    let hash_count = s.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hash_count) {
        let after = &s[hash_count..];
        if after.is_empty() || after.starts_with(char::is_whitespace) {
            s = after.trim_start().trim_end_matches('#').trim_end();
        }
    }

    // Strip unordered list bullets (-, *, +, •) and checkbox prefixes ([ ], [x])
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
        .or_else(|| s.strip_prefix("• "))
    {
        s = rest.trim_start();
        if let Some(after_box) = s
            .strip_prefix("[ ] ")
            .or_else(|| s.strip_prefix("[x] "))
            .or_else(|| s.strip_prefix("[X] "))
        {
            s = after_box.trim_start();
        }
    } else {
        // Strip leading numbered list prefixes (`1. `, `2) `) so speech flows naturally
        let digits = s.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && digits <= 3 {
            let rest = &s[digits..];
            if let Some(after_num) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
                s = after_num.trim_start();
            }
        }
    }

    clean_inline_markdown(s, humanize_code)
}

fn clean_inline_markdown(s: &str, humanize_code: bool) -> String {
    let no_links = strip_markdown_links(s);
    let no_ticks = if humanize_code {
        transform_inline_code_spans(&no_links)
    } else {
        no_links.replace('`', "")
    };
    strip_emphasis_markers(&no_ticks)
}

fn transform_inline_code_spans(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('`') {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 1..];
        if let Some(end) = after_open.find('`') {
            let code = after_open[..end].trim();
            let spoken = humanize_code_token(code);
            if !spoken.is_empty() {
                out.push_str(&spoken);
            }
            rest = &after_open[end + 1..];
        } else {
            out.push_str(after_open);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn humanize_code_token(code: &str) -> String {
    if code.is_empty() {
        return String::new();
    }
    // Skip raw JSON/object/array snippets or dense punctuation expressions.
    if (code.starts_with('{') && code.ends_with('}'))
        || (code.starts_with('[') && code.ends_with(']'))
        || code.starts_with("http://")
        || code.starts_with("https://")
        || code.starts_with("file://")
    {
        return String::new();
    }
    let sym_count = code
        .chars()
        .filter(|c| {
            matches!(
                c,
                '{' | '}' | '[' | ']' | '<' | '>' | ';' | '=' | '\\' | '|' | '$'
            )
        })
        .count();
    if sym_count >= 4 && code.len() > 24 {
        return String::new();
    }
    // Windows/Unix file paths -> keep readable basename without extension noise.
    if (code.contains('\\') || code.contains('/')) && !code.contains(' ') {
        let base = code
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(code)
            .split('#')
            .next()
            .unwrap_or(code);
        let stem = base
            .rsplit_once('.')
            .map(|(s, ext)| {
                if matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "rs" | "ts"
                        | "tsx"
                        | "js"
                        | "jsx"
                        | "py"
                        | "json"
                        | "toml"
                        | "md"
                        | "html"
                        | "css"
                        | "exe"
                        | "ps1"
                        | "sh"
                        | "yaml"
                        | "yml"
                        | "gguf"
                ) {
                    s
                } else {
                    base
                }
            })
            .unwrap_or(base);
        return split_identifier_words(stem);
    }
    split_identifier_words(code)
}

fn split_identifier_words(raw: &str) -> String {
    let cleaned = raw
        .replace("::", " ")
        .replace("->", " to ")
        .replace("=>", " to ");
    let mut out = String::with_capacity(cleaned.len() + 8);
    let chars: Vec<char> = cleaned.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            out.push(' ');
            continue;
        }
        if ch == '.'
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_alphabetic()
            && chars[i + 1].is_ascii_alphabetic()
        {
            out.push(' ');
            continue;
        }
        if ch.is_ascii_uppercase() && i > 0 && chars[i - 1].is_ascii_lowercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_spoken_punctuation(input: &str, humanize_code: bool) -> String {
    // 1. Replace Unicode/typographic punctuation that makes Sherpa-ONNX / espeak-ng stutter.
    let mut s = input
        .replace("—", ", ")
        .replace(" — ", ", ")
        .replace(" - ", ", ")
        .replace("→", " to ")
        .replace("->", " to ")
        .replace("=>", " to ")
        .replace('·', ", ")
        .replace('•', ", ")
        .replace('…', "...")
        .replace(['“', '”'], "\"")
        .replace(['‘', '’'], "'")
        .replace('×', " by ");

    // 2. Replace en dashes `–` and `..` ranges between digits (`8–12`, `0..10000`) with " to ".
    s = replace_numeric_ranges(&s);

    // 3. Convert leading approximation tildes (`~$0.027`, `~55`, `~12 GB`) into "about ...".
    s = replace_tildes(&s);

    // 4. Token-level cleanup: drop bare URLs, expand technical units/abbreviations, optionally
    //    humanize bare file paths and snake_case/camelCase identifiers.
    let mut words_out: Vec<String> = Vec::new();
    for raw_tok in s.split_whitespace() {
        let lower = raw_tok.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("file://")
        {
            continue;
        }
        let cleaned_tok = normalize_spoken_token(raw_tok, humanize_code);
        if !cleaned_tok.is_empty() {
            words_out.push(cleaned_tok);
        }
    }

    let mut joined = words_out.join(" ");
    // Tidy punctuation spacing (e.g. " , " -> ", ", ".." -> ".").
    for (pat, rep) in [
        (" ,", ","),
        (" .", "."),
        (" ;", ";"),
        (" :", ":"),
        (" !", "!"),
        (" ?", "?"),
        (",,", ","),
        (",.", "."),
        (".,", "."),
        ("..", "."),
    ] {
        while joined.contains(pat) {
            joined = joined.replace(pat, rep);
        }
    }
    joined.trim().to_string()
}

fn replace_numeric_ranges(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len() + 16);
    let mut i = 0;
    while i < n {
        if chars[i] == '–' {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_digit = i + 1 < n && chars[i + 1].is_ascii_digit();
            if prev_digit && next_digit {
                out.push_str(" to ");
            } else {
                out.push_str(", ");
            }
            i += 1;
            continue;
        }
        if chars[i] == '.'
            && i + 1 < n
            && chars[i + 1] == '.'
            && (i + 2 >= n || chars[i + 2] != '.')
        {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_digit = i + 2 < n && chars[i + 2].is_ascii_digit();
            if prev_digit && next_digit {
                out.push_str(" to ");
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn replace_tildes(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len() + 16);
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '~' {
            let next_num_or_curr = i + 1 < n
                && (chars[i + 1].is_ascii_digit()
                    || matches!(chars[i + 1], '$' | '€' | '£' | '<' | '>'));
            if next_num_or_curr {
                if !out.is_empty() && !out.ends_with([' ', '(', '[']) {
                    out.push(' ');
                }
                out.push_str("about ");
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn normalize_spoken_token(raw: &str, humanize_code: bool) -> String {
    // Strip decorative emoji / box-drawing symbols that confuse neural TTS phonemizers.
    let stripped: String = raw
        .chars()
        .filter(|&c| {
            !matches!(
                c,
                '✅' | '❌'
                    | '⚠'
                    | '⚡'
                    | '🔥'
                    | '🎯'
                    | '🚀'
                    | '✨'
                    | '💡'
                    | '📌'
                    | '📋'
                    | '🔧'
                    | '🔒'
                    | '🟢'
                    | '🔴'
                    | '🟡'
                    | '\u{fe0f}'
            )
        })
        .collect();
    if stripped.is_empty() {
        return String::new();
    }

    let (lead, core, trail) = split_wrapping_punct(&stripped);
    if core.is_empty() {
        return String::new();
    }

    let expanded = match core.to_ascii_lowercase().as_str() {
        "tok/s" | "t/s" => "tokens per second".to_string(),
        "e.g." | "e.g" => "for example".to_string(),
        "i.e." | "i.e" => "that is".to_string(),
        "vs." => "versus".to_string(),
        "etc." => "and so on".to_string(),
        "gbps" => "gigabits per second".to_string(),
        "mbps" => "megabits per second".to_string(),
        _ => {
            if let Some(num_unit) = expand_compact_unit(core) {
                num_unit
            } else if humanize_code
                && ((core.contains('\\') || core.contains('/'))
                    || core.contains("::")
                    || core.contains('_'))
            {
                humanize_code_token(core)
            } else {
                core.to_string()
            }
        }
    };

    if expanded.is_empty() {
        String::new()
    } else {
        format!("{lead}{expanded}{trail}")
    }
}

fn split_wrapping_punct(s: &str) -> (&str, &str, &str) {
    let lead_len = s
        .bytes()
        .take_while(|&b| matches!(b, b'(' | b'[' | b'"' | b'\''))
        .count();
    let rest = &s[lead_len..];
    let trail_len = rest
        .bytes()
        .rev()
        .take_while(|&b| {
            matches!(
                b,
                b',' | b';' | b':' | b'!' | b'?' | b')' | b']' | b'"' | b'\''
            )
        })
        .count();
    let core_end = rest.len().saturating_sub(trail_len);
    let mut core = &rest[..core_end];
    let mut trail = &rest[core_end..];
    // Preserve trailing '.' for abbreviations like `e.g.`, `i.e.`, `vs.`, `etc.`; otherwise split it off.
    if core.ends_with('.')
        && !matches!(
            core.to_ascii_lowercase().as_str(),
            "e.g." | "i.e." | "vs." | "etc." | "dr." | "mr." | "ms." | "mrs."
        )
    {
        let dot_pos = core.len() - 1;
        core = &rest[..dot_pos];
        trail = &rest[dot_pos..];
    }
    (&s[..lead_len], core, trail)
}

fn expand_compact_unit(core: &str) -> Option<String> {
    let num_len = core
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'.' || *b == b',')
        .count();
    if num_len == 0 || num_len >= core.len() {
        return None;
    }
    let num = &core[..num_len];
    if !num.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let suffix = &core[num_len..];
    let unit = match suffix {
        "ms" => "milliseconds",
        "tok/s" => "tokens per second",
        "GB" | "GiB" => "gigabytes",
        "MB" | "MiB" => "megabytes",
        "KB" | "KiB" => "kilobytes",
        "Gbps" => "gigabits per second",
        "Mbps" => "megabits per second",
        _ => return None,
    };
    Some(format!("{num} {unit}"))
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
