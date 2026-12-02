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
    stdin: Option<ChildStdin>,
    tasks: Vec<JoinHandle<()>>,
    on_event: SttCallback,
}

/// Native Windows Speech-to-Text dictation helper backed by `System.Speech.Recognition.SpeechRecognitionEngine`.
///
/// Uses an inline C# `Add-Type` callback bridge that writes `PARTIAL:`, `FINAL:`, `ERROR:`, and
/// `STOPPED` directly to stdout from .NET event handlers (avoiding Windows PowerShell
/// `Register-ObjectEvent` runspace starvation under synchronous `[Console]::In.ReadLine()`).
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
                    match ev {
                        SttEvent::Stopped => {
                            if listening_out.swap(false, Ordering::SeqCst) {
                                cb_out(SttEvent::Stopped);
                            }
                        }
                        SttEvent::Error(msg) => {
                            listening_out.store(false, Ordering::SeqCst);
                            cb_out(SttEvent::Error(msg));
                        }
                        other => cb_out(other),
                    }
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
            if !collected.is_empty()
                && listening_err.swap(false, Ordering::SeqCst)
                && let Some(msg) = classify_stt_stderr(&collected.join("\n"))
            {
                cb_err(SttEvent::Error(msg));
            }
        });

        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ActiveDictation {
            child,
            stdin,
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
            // Dropping stdin signals EOF to the C# reader thread so recognition cancels cleanly.
            drop(session.stdin.take());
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
    if trimmed == "STOPPED" {
        return Some(SttEvent::Stopped);
    }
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
    // PowerShell 5.1 emits harmless `#< CLIXML` progress bars on stderr unless silenced.
    if trimmed.starts_with("#< CLIXML")
        && trimmed.contains("S=\"progress\"")
        && !trimmed.contains("STT_UNAVAILABLE:")
        && !trimmed.contains("S=\"Error\"")
    {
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

/// Builds the PowerShell STT helper script using an inline C# `Add-Type` callback bridge so
/// recognition events flush directly to `[Console]::Out` without being starved by PowerShell's
/// `Register-ObjectEvent` runspace queue while waiting for `STOP` / EOF on stdin.
pub(crate) fn build_stt_dictation_script() -> &'static str {
    r#"$ProgressPreference = 'SilentlyContinue'
try {
  Add-Type -AssemblyName System.Speech
  $src = @'
using System;
using System.Speech.Recognition;
using System.Threading;

public static class GestuSttBridge {
    private static readonly object OutLock = new object();

    private static void Emit(string line) {
        lock (OutLock) {
            Console.Out.WriteLine(line);
            Console.Out.Flush();
        }
    }

    public static void Run() {
        using (var done = new ManualResetEventSlim(false))
        using (var rec = new SpeechRecognitionEngine()) {
            rec.LoadGrammar(new DictationGrammar());
            rec.SetInputToDefaultAudioDevice();
            rec.SpeechHypothesized += (s, e) => {
                if (e.Result != null && !string.IsNullOrEmpty(e.Result.Text)) {
                    Emit("PARTIAL:" + e.Result.Text);
                }
            };
            rec.SpeechRecognized += (s, e) => {
                if (e.Result != null && !string.IsNullOrEmpty(e.Result.Text)) {
                    Emit("FINAL:" + e.Result.Text);
                }
            };
            rec.RecognizeCompleted += (s, e) => {
                if (e.Error != null) {
                    Emit("ERROR:" + e.Error.Message);
                }
                done.Set();
            };

            var stdinThread = new Thread(() => {
                try {
                    string line;
                    while ((line = Console.In.ReadLine()) != null) {
                        if (string.Equals(line.Trim(), "STOP", StringComparison.OrdinalIgnoreCase)) {
                            break;
                        }
                    }
                } catch { }
                try { rec.RecognizeAsyncCancel(); } catch { }
                done.Set();
            });
            stdinThread.IsBackground = true;
            stdinThread.Start();

            rec.RecognizeAsync(RecognizeMode.Multiple);
            done.Wait();
            try { rec.RecognizeAsyncCancel(); } catch { }
        }
        Emit("STOPPED");
    }
}
'@
  Add-Type -TypeDefinition $src -ReferencedAssemblies System.Speech
  [GestuSttBridge]::Run()
} catch {
  $msg = $_.Exception.Message
  if ($_.Exception.InnerException) { $msg = $_.Exception.InnerException.Message }
  [Console]::Error.WriteLine('STT_UNAVAILABLE: ' + $msg)
  [Console]::Out.WriteLine('ERROR:' + $msg)
  [Console]::Out.WriteLine('STOPPED')
  [Console]::Out.Flush()
  exit 2
}"#
}
