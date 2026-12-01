use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gestu_tools::powershell::encode_powershell_utf16le;
use gestu_tools::registry::AttachToJobFn;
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
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("Text to speak is empty".to_string());
        }

        // Stop any previous speech before starting the new utterance.
        self.stop();

        let script = build_tts_speak_script(trimmed, voice, rate, pitch);
        let encoded = encode_powershell_utf16le(&script);

        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Windows TTS helper: {e}"))?;
        if let Some(pid) = child.id()
            && let Some(attach) = &self.attach_child_pid
        {
            attach(pid);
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

pub(crate) fn build_tts_speak_script(
    text: &str,
    voice: Option<&str>,
    rate: f32,
    pitch: f32,
) -> String {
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

    let escaped_xml = escape_xml(text);
    let pitch_attr = if pitch_pct >= 0 {
        format!("+{pitch_pct}%")
    } else {
        format!("{pitch_pct}%")
    };

    if pitch_pct == 0 {
        // Plain text inside PowerShell single quotes (with `'` doubled).
        let ps_text = text.replace('\'', "''");
        format!(
            "Add-Type -AssemblyName System.Speech; \
             $synth = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
             $synth.Rate = {sapi_rate}; \
             {voice_stmt}\
             $synth.Speak('{ps_text}'); \
             $synth.Dispose()"
        )
    } else {
        // SSML with XML-escaped body (no literal `'` remains because `escape_xml` turns `'` into `&apos;`).
        format!(
            "Add-Type -AssemblyName System.Speech; \
             $synth = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
             $synth.Rate = {sapi_rate}; \
             {voice_stmt}\
             $ssml = '<speak version=\"1.0\" xmlns=\"http://www.w3.org/2001/10/synthesis\" xml:lang=\"en-US\"><prosody pitch=\"{pitch_attr}\">{escaped_xml}</prosody></speak>'; \
             $synth.SpeakSsml($ssml); \
             $synth.Dispose()"
        )
    }
}

pub(crate) fn build_tts_list_voices_script() -> &'static str {
    "Add-Type -AssemblyName System.Speech; \
     $synth = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
     $synth.GetInstalledVoices() | Where-Object { $_.Enabled } | ForEach-Object { $_.VoiceInfo.Name }; \
     $synth.Dispose()"
}
