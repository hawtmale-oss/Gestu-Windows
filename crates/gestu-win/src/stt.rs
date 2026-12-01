use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gestu_tools::powershell::encode_powershell_utf16le;
use gestu_tools::registry::AttachToJobFn;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::task::JoinHandle;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SttEvent {
    Partial(String),
    Final(String),
    Error(String),
    Stopped,
}

pub type SttCallback = Arc<dyn Fn(SttEvent) + Send + Sync>;

struct ActiveDictation {
    child: Child,
    _stdin: Option<ChildStdin>,
    tasks: Vec<JoinHandle<()>>,
    on_event: SttCallback,
}

/// Native Windows Speech-to-Text dictation helper backed by `System.Speech.Recognition.SpeechRecognitionEngine`.
/// Gracefully reports an informative `SttEvent::Error` if Windows Speech Recognition or a default
/// microphone is unavailable rather than panicking.
pub struct WindowsStt {
    active: Arc<Mutex<Option<ActiveDictation>>>,
    listening: Arc<AtomicBool>,
    attach_child_pid: Option<AttachToJobFn>,
}

impl Default for WindowsStt {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsStt {
    pub fn new() -> Self {
        Self {
            active: Arc::new(Mutex::new(None)),
            listening: Arc::new(AtomicBool::new(false)),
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

    pub fn is_listening(&self) -> bool {
        self.listening.load(Ordering::SeqCst)
    }

    /// Starts dictation, streaming partial/final transcripts and status updates to `on_event`.
    pub fn start(&self, on_event: SttCallback) -> Result<(), String> {
        self.stop();

        let script = build_stt_dictation_script();
        let encoded = encode_powershell_utf16le(script);

        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Windows STT helper: {e}"))?;
        if let Some(pid) = child.id()
            && let Some(attach) = &self.attach_child_pid
        {
            attach(pid);
        }

        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Windows STT helper missing stdout pipe".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Windows STT helper missing stderr pipe".to_string())?;

        self.listening.store(true, Ordering::SeqCst);

        let cb_out = on_event.clone();
        let listening_out = self.listening.clone();
        let stdout_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(ev) = parse_stt_stdout_line(&line) {
                    cb_out(ev);
                }
            }
            if listening_out.swap(false, Ordering::SeqCst) {
                cb_out(SttEvent::Stopped);
            }
        });

        let cb_err = on_event.clone();
        let listening_err = self.listening.clone();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut collected = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.is_empty() && collected.len() < 16 {
                    collected.push(trimmed.to_string());
                }
            }
            if !collected.is_empty() && let Some(msg) = classify_stt_stderr(&collected.join("\n")) {
                listening_err.store(false, Ordering::SeqCst);
                cb_err(SttEvent::Error(msg));
            }
        });

        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ActiveDictation {
            child,
            _stdin: stdin,
            tasks: vec![stdout_task, stderr_task],
            on_event,
        });

        Ok(())
    }

    /// Stops any active dictation session cleanly and kills the helper child process.
    pub fn stop(&self) {
        let was_listening = self.listening.swap(false, Ordering::SeqCst);
        let active = {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(mut session) = active {
            drop(session._stdin.take());
            let _ = session.child.start_kill();
            for handle in session.tasks.drain(..) {
                handle.abort();
            }
            if was_listening {
                (session.on_event)(SttEvent::Stopped);
            }
        }
    }
}

impl Drop for WindowsStt {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn parse_stt_stdout_line(line: &str) -> Option<SttEvent> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("PARTIAL:") {
        let text = rest.trim();
        if !text.is_empty() {
            return Some(SttEvent::Partial(text.to_string()));
        }
    } else if let Some(rest) = trimmed.strip_prefix("FINAL:") {
        let text = rest.trim();
        if !text.is_empty() {
            return Some(SttEvent::Final(text.to_string()));
        }
    } else if let Some(rest) = trimmed.strip_prefix("ERROR:") {
        let text = rest.trim();
        if !text.is_empty() {
            return Some(SttEvent::Error(text.to_string()));
        }
    }
    None
}

pub(crate) fn classify_stt_stderr(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("STT_UNAVAILABLE:") {
        let detail = rest.trim();
        return Some(format!(
            "Windows speech dictation is unavailable (no microphone or Windows Speech Recognition engine configured): {detail}"
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("no recognizer")
        || lower.contains("audio device")
        || lower.contains("microphone")
        || lower.contains("speechrecognitionengine")
    {
        return Some(format!(
            "Windows speech dictation is unavailable (check microphone and Windows Speech Recognition settings): {trimmed}"
        ));
    }
    Some(format!("Windows speech dictation error: {trimmed}"))
}

pub(crate) fn build_stt_dictation_script() -> &'static str {
    "try { \
       Add-Type -AssemblyName System.Speech; \
       $rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine; \
       $rec.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar)); \
       $rec.SetInputToDefaultAudioDevice(); \
       $null = Register-ObjectEvent -InputObject $rec -EventName SpeechHypothesized -Action { \
         if ($EventArgs.Result -and $EventArgs.Result.Text) { \
           [Console]::Out.WriteLine('PARTIAL:' + $EventArgs.Result.Text); \
           [Console]::Out.Flush(); \
         } \
       }; \
       $null = Register-ObjectEvent -InputObject $rec -EventName SpeechRecognized -Action { \
         if ($EventArgs.Result -and $EventArgs.Result.Text) { \
           [Console]::Out.WriteLine('FINAL:' + $EventArgs.Result.Text); \
           [Console]::Out.Flush(); \
         } \
       }; \
       $rec.RecognizeAsync([System.Speech.Recognition.RecognizeMode]::Multiple); \
       while ($null -ne [Console]::In.ReadLine()) { Start-Sleep -Milliseconds 50 }; \
       $rec.RecognizeAsyncCancel(); \
       $rec.Dispose(); \
     } catch { \
       [Console]::Error.WriteLine('STT_UNAVAILABLE: ' + $_.Exception.Message); \
       exit 2; \
     }"
}
