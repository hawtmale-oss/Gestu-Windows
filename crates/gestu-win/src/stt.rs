use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gestu_tools::powershell::encode_powershell_utf16le;
use gestu_tools::registry::AttachToJobFn;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::task::JoinHandle;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttSessionMode {
    /// Single dictation turn (stops once speech ends).
    Once,
    /// Persistent voice chat: starts listening immediately, switches to command/barge-in mode
    /// while the assistant thinks or speaks, and supports `resume_turn()` for barge-in & next turn.
    VoiceChat,
    /// Persistent wake-word mode ("Hey Gestu"): starts asleep in Waiting mode.
    HandsFree,
}

/// Configuration for the out-of-process Sherpa-ONNX speech recognition worker.
#[derive(Debug, Clone)]
pub struct SherpaListenConfig {
    pub pack_root: std::path::PathBuf,
    pub device_name: Option<String>,
    pub asr_model_id: String,
    pub pause_timeout_secs: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SttEvent {
    Ready,
    Level(u8),
    Processing,
    Awake,
    Idle,
    Sleep,
    Interrupt,
    FollowUp(String),
    End,
    Mute,
    Partial(String),
    Final(String),
    Error(String),
    Stopped,
}

pub type SttCallback = Arc<dyn Fn(SttEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SttControlCmd {
    Resume,
    Commands,
    Sleep,
}

struct ActiveDictation {
    child: Child,
    stdin: Option<ChildStdin>,
    control: Option<tokio::sync::mpsc::Sender<SttControlCmd>>,
    tasks: Vec<JoinHandle<()>>,
    on_event: SttCallback,
}

#[cfg(test)]
#[test]
fn worker_events_keep_readiness_and_commands_separate_from_text() {
    for (line, expected) in [
        ("READY", SttEvent::Ready),
        ("PROCESSING", SttEvent::Processing),
        ("CONTROL:AWAKE", SttEvent::Awake),
        ("CONTROL:IDLE", SttEvent::Idle),
        ("CONTROL:SLEEP", SttEvent::Sleep),
        ("CONTROL:INTERRUPT", SttEvent::Interrupt),
        (
            "CONTROL:FOLLOWUP:Where are we?",
            SttEvent::FollowUp("Where are we?".into()),
        ),
        ("CONTROL:END", SttEvent::End),
        ("CONTROL:MUTE", SttEvent::Mute),
        ("FINAL:CONTROL:END", SttEvent::Final("CONTROL:END".into())),
    ] {
        assert_eq!(parse_stt_stdout_line(line), Some(expected));
    }
    assert_eq!(parse_stt_stdout_line("CONTROL:UNKNOWN"), None);
    assert_eq!(parse_stt_stdout_line("CONTROL:FOLLOWUP:  "), None);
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
        self.start_with_model(on_event, None)
    }

    pub fn start_with_model(
        &self,
        on_event: SttCallback,
        model: Option<&std::path::Path>,
    ) -> Result<(), String> {
        self.start_session(on_event, model, false)
    }

    /// Return the running local command recognizer to open dictation after
    /// playback. It discards speaker audio before acknowledging the handoff.
    pub fn resume_turn(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|session| session.control.as_ref())
            .is_some_and(|tx| tx.try_send(SttControlCmd::Resume).is_ok())
    }

    /// Switch the running local recognizer into playback/barge-in `Commands` mode immediately so
    /// spoken stop/interrupt phrases ("Stop", "Hold on", "Stop talking", "Chill out") fire right
    /// away even if the turn started from typed text or a prior barge-in.
    pub fn enter_commands_mode(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|session| session.control.as_ref())
            .is_some_and(|tx| tx.try_send(SttControlCmd::Commands).is_ok())
    }

    /// Move the running local recognizer into wake-word standby (`Mode::Waiting`) without
    /// restarting the speech worker process.
    pub fn enter_standby(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|session| session.control.as_ref())
            .is_some_and(|tx| tx.try_send(SttControlCmd::Sleep).is_ok())
    }

    pub fn start_session(
        &self,
        on_event: SttCallback,
        model: Option<&std::path::Path>,
        hands_free: bool,
    ) -> Result<(), String> {
        let mode = if hands_free {
            SttSessionMode::HandsFree
        } else {
            SttSessionMode::Once
        };
        self.start_session_mode(on_event, model, mode)
    }

    pub fn start_session_mode(
        &self,
        on_event: SttCallback,
        model: Option<&std::path::Path>,
        mode: SttSessionMode,
    ) -> Result<(), String> {
        let cfg = model.map(|root| SherpaListenConfig {
            pack_root: root.to_path_buf(),
            device_name: None,
            asr_model_id: gestu_voice::asr_catalog::DEFAULT_ASR_MODEL_ID.to_string(),
            pause_timeout_secs: 1.6,
        });
        self.start_session_with_config(on_event, cfg.as_ref(), mode)
    }

    pub fn start_session_with_config(
        &self,
        on_event: SttCallback,
        config: Option<&SherpaListenConfig>,
        mode: SttSessionMode,
    ) -> Result<(), String> {
        self.stop();
        let persistent = mode != SttSessionMode::Once;
        if mode == SttSessionMode::HandsFree && config.is_none() {
            return Err("Install the Jenny speech pack to use Hey Gestu.".into());
        }
        let mut cmd = if let Some(cfg) = config {
            let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
            let worker_mode = match mode {
                SttSessionMode::Once => "listen",
                SttSessionMode::VoiceChat => "voice-chat",
                SttSessionMode::HandsFree => "hands-free",
            };
            cmd.arg(gestu_voice::WORKER_ARG)
                .arg(worker_mode)
                .arg(&cfg.pack_root)
                .arg(cfg.pause_timeout_secs.clamp(0.7, 3.5).to_string())
                .arg(&cfg.asr_model_id)
                .arg(cfg.device_name.as_deref().unwrap_or(""));
            cmd
        } else {
            let encoded = encode_powershell_utf16le(build_stt_dictation_script());
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
            cmd
        };
        let is_sherpa = config.is_some();
        cmd.kill_on_drop(true)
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

        let mut stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Windows STT helper missing stdout pipe".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Windows STT helper missing stderr pipe".to_string())?;

        let mut tasks = Vec::new();
        let control = if persistent && is_sherpa {
            let mut input = stdin
                .take()
                .ok_or("Speech worker is missing its control pipe.")?;
            let (tx, mut rx) = tokio::sync::mpsc::channel::<SttControlCmd>(8);
            tasks.push(tokio::spawn(async move {
                while let Some(cmd) = rx.recv().await {
                    let line: &[u8] = match cmd {
                        SttControlCmd::Resume => b"RESUME\n",
                        SttControlCmd::Commands => b"COMMANDS\n",
                        SttControlCmd::Sleep => b"SLEEP\n",
                    };
                    if input.write_all(line).await.is_err() {
                        break;
                    }
                    let _ = input.flush().await;
                }
            }));
            Some(tx)
        } else {
            None
        };
        // Register this child before a fast callback can stop its own session.
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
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
                        other if listening_out.load(Ordering::SeqCst) => cb_out(other),
                        _ => break,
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
            if !is_sherpa
                && !collected.is_empty()
                && listening_err.swap(false, Ordering::SeqCst)
                && let Some(msg) = classify_stt_stderr(&collected.join("\n"))
            {
                cb_err(SttEvent::Error(msg));
            }
        });

        tasks.extend([stdout_task, stderr_task]);
        *guard = Some(ActiveDictation {
            child,
            stdin,
            control,
            tasks,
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
    if let Some(text) = line.trim().strip_prefix("CONTROL:FOLLOWUP:") {
        return (!text.trim().is_empty()).then(|| SttEvent::FollowUp(text.trim().to_owned()));
    }
    let trimmed = line.trim();
    if let Some(raw) = trimmed.strip_prefix("LEVEL:") {
        return raw
            .parse::<u8>()
            .ok()
            .filter(|v| (1..=100).contains(v))
            .map(SttEvent::Level);
    }
    match trimmed {
        "READY" => return Some(SttEvent::Ready),
        "PROCESSING" => return Some(SttEvent::Processing),
        "CONTROL:AWAKE" => return Some(SttEvent::Awake),
        "CONTROL:IDLE" => return Some(SttEvent::Idle),
        "CONTROL:SLEEP" => return Some(SttEvent::Sleep),
        "CONTROL:INTERRUPT" => return Some(SttEvent::Interrupt),
        "CONTROL:END" => return Some(SttEvent::End),
        "CONTROL:MUTE" => return Some(SttEvent::Mute),
        "STOPPED" => return Some(SttEvent::Stopped),
        _ => {}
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
            int ready = 0;
            rec.AudioStateChanged += (s, e) => {
                if (e.AudioState != AudioState.Stopped && Interlocked.Exchange(ref ready, 1) == 0)
                    Emit("READY");
            };
            rec.AudioLevelUpdated += (s, e) => {
                if (Interlocked.Exchange(ref ready, 1) == 0) Emit("READY");
                if (e.AudioLevel > 2) Emit("LEVEL:" + e.AudioLevel);
            };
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
