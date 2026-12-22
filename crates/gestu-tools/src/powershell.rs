use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

const MAX_OUTPUT_CHARS: usize = 9_400;
const MAX_STDERR_CHARS: usize = 3_900;
const MAX_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 1024 * 1024;
const SHELL_TIMEOUT: Duration = Duration::from_secs(45);
const SHELL_MAX_TIMEOUT_SECS: u64 = 600;
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(500);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Per-command Win32 Job Object guard for unsandboxed host PowerShell execution.
///
/// Intentionally omits `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so normal commands that launch
/// detached GUI/background apps (e.g. `Start-Process`) leave those apps alive after exit.
/// Instead, calls `TerminateJobObject` explicitly on timeout, process error, or future
/// drop/cancellation before `child.wait()` succeeds.
#[cfg(windows)]
struct UnsandboxedJobGuard {
    handle: windows::Win32::Foundation::HANDLE,
    kill_on_drop: bool,
}

#[cfg(windows)]
unsafe impl Send for UnsandboxedJobGuard {}

#[cfg(windows)]
impl UnsandboxedJobGuard {
    fn attach(pid: u32) -> Option<Self> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            let Ok(proc_handle) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
            else {
                let _ = CloseHandle(job);
                return None;
            };
            let assigned = AssignProcessToJobObject(job, proc_handle).is_ok();
            let _ = CloseHandle(proc_handle);
            if !assigned {
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self {
                handle: job,
                kill_on_drop: true,
            })
        }
    }

    fn disarm(&mut self) {
        self.kill_on_drop = false;
    }

    fn terminate(&mut self) {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        if !self.handle.is_invalid() {
            unsafe {
                let _ = TerminateJobObject(self.handle, 1);
            }
            self.kill_on_drop = false;
        }
    }
}

#[cfg(windows)]
impl Drop for UnsandboxedJobGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::TerminateJobObject;
        if !self.handle.is_invalid() {
            unsafe {
                if self.kill_on_drop {
                    let _ = TerminateJobObject(self.handle, 1);
                }
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// Reads at most `max_bytes` from `reader` into memory while safely draining any remaining bytes
/// so a noisy child process cannot cause unbounded memory growth or stall on a full pipe.
pub(crate) async fn read_capped_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let remaining = max_bytes - out.len();
                    let take = remaining.min(n);
                    out.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (out, truncated)
}

struct HeadTailCollector {
    max_bytes: usize,
    head_budget: usize,
    tail_budget: usize,
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    total_bytes: usize,
    truncated: bool,
    count: crate::progress::Count,
}

impl HeadTailCollector {
    fn new(max_bytes: usize, count: crate::progress::Count) -> Self {
        let head_budget = if max_bytes == 0 {
            0
        } else {
            (max_bytes / 4).max(1024).min(max_bytes)
        };
        let tail_budget = max_bytes.saturating_sub(head_budget);
        Self {
            max_bytes,
            head_budget,
            tail_budget,
            head: Vec::with_capacity(head_budget.min(8192)),
            tail: std::collections::VecDeque::with_capacity(tail_budget.min(8192)),
            total_bytes: 0,
            truncated: false,
            count,
        }
    }

    fn push(&mut self, mut slice: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(slice.len());
        self.count.add(slice.len());
        if self.max_bytes == 0 {
            if !slice.is_empty() {
                self.truncated = true;
            }
            return;
        }
        if self.head.len() < self.head_budget {
            let take = (self.head_budget - self.head.len()).min(slice.len());
            self.head.extend_from_slice(&slice[..take]);
            slice = &slice[take..];
        }
        if !slice.is_empty() && self.tail_budget > 0 {
            if slice.len() > self.tail_budget {
                self.tail.clear();
                self.tail.extend(&slice[slice.len() - self.tail_budget..]);
                self.truncated = true;
            } else {
                let overflow = (self.tail.len() + slice.len()).saturating_sub(self.tail_budget);
                if overflow > 0 {
                    self.tail.drain(..overflow);
                    self.truncated = true;
                }
                self.tail.extend(slice);
            }
        } else if !slice.is_empty() {
            self.truncated = true;
        }
    }

    async fn drain_from<R: AsyncRead + Unpin>(&mut self, reader: Option<R>) {
        let Some(mut reader) = reader else {
            return;
        };
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => self.push(&buf[..n]),
            }
        }
    }

    fn finish(mut self) -> (Vec<u8>, bool, usize) {
        if self.max_bytes == 0 {
            return (Vec::new(), self.total_bytes > 0, self.total_bytes);
        }
        if !self.truncated {
            self.head.extend(self.tail);
            return (self.head, false, self.total_bytes);
        }
        let omitted = self
            .total_bytes
            .saturating_sub(self.head.len() + self.tail.len());
        let marker = format!(
            "\n\n... [{omitted} bytes omitted from middle of output; tail preserved below] ...\n\n"
        );
        let mut combined = Vec::with_capacity(self.head.len() + marker.len() + self.tail.len());
        combined.extend_from_slice(&self.head);
        combined.extend_from_slice(marker.as_bytes());
        combined.extend(self.tail);
        (combined, true, self.total_bytes)
    }
}

/// Reads from `reader` preserving both the leading head (25%) and trailing tail (75%) up to
/// `max_bytes` so compiler diagnostics and test-failure summaries at the end of noisy build logs
/// are never discarded.
#[cfg(test)]
pub(crate) async fn read_head_tail_stream<R: AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> (Vec<u8>, bool, usize) {
    let mut collector = HeadTailCollector::new(max_bytes, crate::progress::current());
    collector.drain_from(Some(reader)).await;
    collector.finish()
}

fn cap_head_tail_chars(text: &str, max_chars: usize) -> (String, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text.to_string(), false);
    }
    let marker_est = "\n... [0000000 chars omitted; tail preserved] ...\n"
        .chars()
        .count();
    let usable = max_chars.saturating_sub(marker_est);
    let head_n = (usable / 4).min(usable);
    let tail_n = usable.saturating_sub(head_n);
    let omitted = total.saturating_sub(head_n + tail_n);
    let marker = format!("\n... [{omitted} chars omitted; tail preserved] ...\n");
    let head: String = text.chars().take(head_n).collect();
    let tail: String = text.chars().skip(total.saturating_sub(tail_n)).collect();
    (format!("{head}{marker}{tail}"), true)
}

/// Removes the Windows `\\?\` verbatim prefix from a path when safe so Windows PowerShell 5.1
/// and child CLI tools (which reject `\\?\C:\...` working directories) run cleanly.
pub(crate) fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(local) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(local);
    }
    path
}

/// Resolves an optional `cwd` relative to `workspace_dir` (or inside an allowed root) without
/// allowing `..` traversal outside the workspace.
pub(crate) fn resolve_shell_cwd(
    workspace_dir: &std::path::Path,
    raw: Option<&str>,
) -> Result<PathBuf, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        let _ = std::fs::create_dir_all(workspace_dir);
        return Ok(strip_windows_verbatim(workspace_dir.to_path_buf()));
    };
    let candidate = PathBuf::from(raw);
    let joined = if candidate.is_absolute() {
        candidate
    } else {
        workspace_dir.join(candidate)
    };
    let canon_ws =
        std::fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
    let canon_target = std::fs::canonicalize(&joined).map_err(|e| {
        format!("Working directory '{raw}' does not exist or cannot be accessed: {e}")
    })?;
    if !canon_target.is_dir() {
        return Err(format!("Working directory '{raw}' is not a directory."));
    }
    if !canon_target.starts_with(&canon_ws) {
        return Err(format!(
            "Working directory '{raw}' is outside workspace '{}'.",
            workspace_dir.display()
        ));
    }
    Ok(strip_windows_verbatim(canon_target))
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `-EncodedCommand`.
pub fn encode_powershell_utf16le(script: &str) -> String {
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    BASE64.encode(utf16)
}

pub fn default_documents_gestu_workspace() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let docs = PathBuf::from(profile).join("Documents").join("Gestu");
        let _ = std::fs::create_dir_all(&docs);
        return docs;
    }
    let tmp = std::env::temp_dir().join("Gestu");
    let _ = std::fs::create_dir_all(&tmp);
    tmp
}

/// Keep valid JSON and both ends of each stream in the model's context.
/// Include page handles before the generic registry truncation step can
/// sever the JSON or discard the contents a user actually asked to read.
pub(crate) fn page_output(
    output: &mut Value,
    store: Option<&crate::tool_results::ToolResultStore>,
) {
    let mut paged = false;
    let budget = crate::tool_results::model_limit("execute_shell_command").saturating_sub(1300);
    for (field, max) in [("stdout", MAX_OUTPUT_CHARS), ("stderr", MAX_STDERR_CHARS)] {
        if !output[field].is_string() {
            continue;
        }
        let value = output[field].take();
        let raw = value.as_str().unwrap();
        let field_truncated = format!("{field}_truncated");
        let capped = output[&field_truncated] == true;
        let mut budget = max.min(if field == "stdout" {
            budget * 2 / 3
        } else {
            budget / 3
        });
        let mut preview = cap_head_tail_chars(raw, budget).0;
        // JSON escapes, especially in Windows paths and control characters,
        // can otherwise push a valid preview over the registry limit.
        let limit = budget + 100;
        while serde_json::to_string(&preview)
            .unwrap_or_default()
            .chars()
            .count()
            > limit
        {
            budget = budget * 3 / 4;
            preview = cap_head_tail_chars(raw, budget).0;
        }
        if preview != raw || capped {
            output[&field_truncated] = true.into();
            output[format!("{field}_capture_capped")] = capped.into();
            if let Some(entry) = store.and_then(|s| s.record_shell(raw, output)) {
                output[format!("{field}_id")] = entry.id.into();
                output[format!("{field}_chars")] = entry.original_chars.into();
                paged = true;
            } else {
                output[format!("{field}_storage_error")] =
                    "Could not store the full stream. Request a smaller range.".into();
            }
        }
        output[field] = preview.into();
    }
    if output["stdout_truncated"] == true || output["stderr_truncated"] == true {
        output["truncated"] = true.into();
    }
    if paged {
        output["paging"]="Use read_result with stdout_id or stderr_id as id and offset/length or grep. If capture_capped, the middle exceeds the capture limit. Read a narrower source range.".into();
    }
}

pub struct WindowsShellCommandTool;

impl Tool for WindowsShellCommandTool {
    fn id(&self) -> &'static str {
        "execute_shell_command"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Run a PowerShell command for code, git, builds, CLI tools, and bulk file scripts ONLY. NEVER use PowerShell (Start-Process, Get-Process, Add-Type, WScript.Shell, SendKeys, -Verb RunAs) to launch GUI apps, list/focus/move windows, read UI, or simulate mouse/keyboard — use desktop_observe, desktop_act, desktop_launch_app, desktop_list_windows, desktop_window, and desktop_ui_action instead. Avoid broad recursive Get-ChildItem over Desktop/AppData/Program Files/drive roots. Use bg_start for daemons, calculate for math, gestu-widget for charts.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "PowerShell command" },
                    "cwd": { "type": "string", "description": "Workspace subdir" },
                    "env": { "type": "object", "description": "Env vars (string values)" },
                    "sandbox": { "type": "string", "enum": ["auto", "workspace-write", "read-only", "off"], "description": "Sandbox mode (default 'auto')" },
                    "allow_network": { "type": "boolean", "description": "Allow outbound network in sandbox (default false)" },
                    "as_root": { "type": "boolean", "description": "Run elevated/admin" },
                    "timeout_seconds": { "type": "integer", "description": "Timeout 1..600s (default 45)" }
                },
                "required": ["command"]
            }),
        }
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(cmd_str) = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "command is required" });
            };

            let run_cwd = match resolve_shell_cwd(
                &ctx.workspace_dir,
                args.get("cwd").and_then(|v| v.as_str()),
            ) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };

            let as_root = args
                .get("as_root")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if as_root {
                let allowed = match &ctx.gates {
                    Some(g) => g
                        .root
                        .authorize(
                            &format!(
                                "Administrator · once · {}\n{cmd_str}\nAudit in Settings → Tools",
                                run_cwd.display()
                            ),
                            ctx.unattended,
                            Utc::now().timestamp_millis(),
                        )
                        .await,
                    None => false,
                };
                if !allowed {
                    return json!({
                        "success": false,
                        "error": "Administrator/root execution is disabled or declined by user."
                    });
                }
            } else if !ctx.unattended
                && let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::ShellCommand,
                        "Execute PowerShell command",
                        cmd_str.chars().take(120).collect::<String>(),
                        vec![
                            ("Command".into(), cmd_str.to_string()),
                            ("Workspace".into(), run_cwd.display().to_string()),
                        ],
                        "",
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined execute_shell_command." });
            }

            let timeout = args
                .get("timeout_seconds")
                .and_then(|v| v.as_u64())
                .map(|s| Duration::from_secs(s.clamp(1, SHELL_MAX_TIMEOUT_SECS)))
                .unwrap_or(SHELL_TIMEOUT);

            // AppContainer can start the PowerShell provider on another drive
            // even when CreateProcess received the right working directory.
            // Resolve relative paths in the validated workspace or fail closed.
            let location = run_cwd.to_string_lossy().replace('\'', "''");
            let utf8_script = format!(
                "$ProgressPreference = 'SilentlyContinue'; [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8;\n\
                 try {{ Set-Location -LiteralPath '{location}' -ErrorAction Stop }} catch {{\n\
                    try {{ New-PSDrive -Name GestuWorkspace -PSProvider FileSystem -Root '{location}' -ErrorAction Stop | Out-Null; Set-Location -LiteralPath 'GestuWorkspace:\\' -ErrorAction Stop }}\n\
                    catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}\n\
                 }}\n{cmd_str}"
            );
            let encoded = encode_powershell_utf16le(&utf8_script);

            let mut extra_env = std::collections::BTreeMap::new();
            if let Some(env_map) = args.get("env").and_then(|v| v.as_object()) {
                for (k, v) in env_map {
                    if !k.trim().is_empty()
                        && let Some(val) = v.as_str()
                    {
                        extra_env.insert(k.trim().to_string(), val.to_string());
                    }
                }
            }

            let is_readonly_subagent = ctx.subagent_mode.as_deref() == Some("readonly");
            let sandbox_mode = if is_readonly_subagent {
                // Read-only subagents ALWAYS run PowerShell inside the kernel AppContainer
                // read-only sandbox with no network, even when the parent has Full Access enabled.
                crate::win_sandbox::SandboxMode::ReadOnly
            } else {
                crate::win_sandbox::resolve_effective_sandbox_mode(
                    &ctx.settings.shell_sandbox_mode(),
                    ctx.settings.is_full_access_mode(),
                    as_root,
                    args.get("sandbox").and_then(|v| v.as_str()),
                )
            };
            let allow_network = if is_readonly_subagent {
                false
            } else {
                args.get("allow_network")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            };

            #[cfg(windows)]
            if sandbox_mode != crate::win_sandbox::SandboxMode::Off {
                let enc_clone = encoded.clone();
                let cwd_clone = run_cwd.clone();
                let env_clone = extra_env.clone();
                let attach_clone = ctx.attach_child_pid.clone();
                let count = crate::progress::current();
                let sb_res = tokio::task::spawn_blocking(move || {
                    count.run(|| {
                        crate::win_sandbox::imp::run_sandboxed_powershell_sync(
                            &enc_clone,
                            &cwd_clone,
                            &env_clone,
                            sandbox_mode,
                            allow_network,
                            timeout,
                            MAX_STDOUT_BYTES,
                            MAX_STDERR_BYTES,
                            attach_clone.as_ref(),
                        )
                    })
                })
                .await;

                match sb_res {
                    Ok(Ok(res)) => {
                        if res.timed_out {
                            return json!({
                                "success": false,
                                "error": format!("Command timed out after {}s", timeout.as_secs()),
                                "sandbox": {
                                    "mode": sandbox_mode.id(),
                                    "backend": res.backend,
                                    "network_blocked": res.network_blocked,
                                    "job_limits": res.job_limits_applied,
                                    "env_secrets_stripped": res.env_secrets_stripped,
                                }
                            });
                        }
                        let stdout = String::from_utf8_lossy(&res.stdout);
                        let stderr = String::from_utf8_lossy(&res.stderr);
                        return json!({
                            "success": res.exit_code == 0,
                            "exit_code": res.exit_code,
                            "stdout": stdout,
                            "stderr": stderr,
                            "stdout_truncated": res.stdout_truncated,
                            "stderr_truncated": res.stderr_truncated,
                            "workspace": run_cwd.display().to_string(),
                            "sandbox": {
                                "mode": sandbox_mode.id(),
                                "backend": res.backend,
                                "network_blocked": res.network_blocked,
                                "job_limits": res.job_limits_applied,
                                "env_secrets_stripped": res.env_secrets_stripped,
                            }
                        });
                    }
                    Ok(Err(e)) => {
                        return json!({
                            "success": false,
                            "error": format!("Windows kernel sandbox ({}) failed to start: {e}", sandbox_mode.id()),
                            "sandbox": {
                                "mode": sandbox_mode.id(),
                                "failed": true,
                            }
                        });
                    }
                    Err(e) => {
                        return json!({
                            "success": false,
                            "error": format!("Windows kernel sandbox task panicked: {e}"),
                        });
                    }
                }
            }

            let mut proc = Command::new("powershell.exe");
            proc.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
                .current_dir(&run_cwd)
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            for (k, val) in &extra_env {
                proc.env(k, val);
            }

            #[cfg(windows)]
            {
                proc.creation_flags(CREATE_NO_WINDOW);
            }

            let mut child = match proc.spawn() {
                Ok(c) => c,
                Err(e) => {
                    return json!({ "success": false, "error": format!("Failed to spawn powershell.exe: {e}") });
                }
            };

            #[cfg(windows)]
            let mut job_guard: Option<UnsandboxedJobGuard> = None;

            if let Some(pid) = child.id() {
                if let Some(attach) = &ctx.attach_child_pid {
                    attach(pid);
                }
                #[cfg(windows)]
                {
                    job_guard = UnsandboxedJobGuard::attach(pid);
                }
            }

            let stdout_pipe = child.stdout.take();
            let stderr_pipe = child.stderr.take();
            let count = crate::progress::current();
            let mut out_collector = HeadTailCollector::new(MAX_STDOUT_BYTES, count.clone());
            let mut err_collector = HeadTailCollector::new(MAX_STDERR_BYTES, count);

            let wait_res = {
                let mut out_done = false;
                let mut err_done = false;
                let out_fut = out_collector.drain_from(stdout_pipe);
                let err_fut = err_collector.drain_from(stderr_pipe);
                tokio::pin!(out_fut);
                tokio::pin!(err_fut);

                let res = tokio::time::timeout(timeout, async {
                    let wait_fut = child.wait();
                    tokio::pin!(wait_fut);
                    loop {
                        tokio::select! {
                            status = &mut wait_fut => break status,
                            _ = &mut out_fut, if !out_done => { out_done = true; }
                            _ = &mut err_fut, if !err_done => { err_done = true; }
                        }
                    }
                })
                .await;

                if let Ok(Ok(_)) = &res {
                    #[cfg(windows)]
                    if let Some(guard) = job_guard.as_mut() {
                        guard.disarm();
                    }

                    if !out_done || !err_done {
                        let _ = tokio::time::timeout(PIPE_DRAIN_GRACE, async {
                            while !out_done || !err_done {
                                tokio::select! {
                                    _ = &mut out_fut, if !out_done => { out_done = true; }
                                    _ = &mut err_fut, if !err_done => { err_done = true; }
                                }
                            }
                        })
                        .await;
                    }
                }

                res
            };

            match wait_res {
                Ok(Ok(status)) => {
                    let (out_bytes, out_byte_trunc, _) = out_collector.finish();
                    let (err_bytes, err_byte_trunc, _) = err_collector.finish();
                    let stdout = String::from_utf8_lossy(&out_bytes);
                    let stderr = String::from_utf8_lossy(&err_bytes);

                    let exit_code = status.code().unwrap_or(-1);
                    json!({
                        "success": status.success(),
                        "exit_code": exit_code,
                        "stdout": stdout,
                        "stderr": stderr,
                        "stdout_truncated": out_byte_trunc,
                        "stderr_truncated": err_byte_trunc,
                        "workspace": run_cwd.display().to_string(),
                        "sandbox": {
                            "mode": "off",
                            "backend": "unsandboxed_host",
                            "network_blocked": false,
                            "job_limits": ctx.attach_child_pid.is_some(),
                        }
                    })
                }
                Ok(Err(e)) => {
                    #[cfg(windows)]
                    if let Some(guard) = job_guard.as_mut() {
                        guard.terminate();
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    json!({ "success": false, "error": format!("Process error: {e}") })
                }
                Err(_) => {
                    #[cfg(windows)]
                    if let Some(guard) = job_guard.as_mut() {
                        guard.terminate();
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    json!({ "success": false, "error": format!("Command timed out after {}s", timeout.as_secs()) })
                }
            }
        })
    }
}

pub fn powershell_tools() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(WindowsShellCommandTool)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_json_stays_parseable_and_flags_the_outer_bound() {
        let dir = std::env::temp_dir().join(format!("ps-escape-{}", uuid::Uuid::new_v4()));
        let store = crate::tool_results::ToolResultStore::new(&dir, Some("test"));
        let mut data = json!({"stdout":"\"\\\n".repeat(10000),"stderr":"\u{1}".repeat(8000),"stderr_truncated":true});
        page_output(&mut data, Some(&store));
        assert!(data.to_string().len() < crate::tool_results::TOOL_RESULT_SPILL_THRESHOLD_CHARS);
        assert_eq!(data["stderr_capture_capped"], true);
        assert_eq!(data["stdout_capture_capped"], false);
        assert_eq!(
            store
                .get(data["stdout_id"].as_str().unwrap())
                .unwrap()
                .content,
            "\"\\\n".repeat(10000)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn head_tail_stream_preserves_tail_errors() {
        let mut payload = String::from("HEADER_START\n");
        payload.push_str(&"filler line for compile progress\n".repeat(400));
        payload.push_str("error[E0425]: cannot find value `missing_sym` in this scope\n");
        let (bytes, truncated, total) =
            read_head_tail_stream(std::io::Cursor::new(payload.as_bytes()), 2048).await;
        assert!(truncated);
        assert_eq!(total, payload.len());
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HEADER_START"));
        assert!(text.contains("omitted from middle"));
        assert!(text.contains("error[E0425]: cannot find value `missing_sym`"));
    }

    #[test]
    fn resolve_shell_cwd_blocks_escape() {
        let ws = std::env::temp_dir().join(format!("gestu-cwd-test-{}", uuid::Uuid::new_v4()));
        let sub = ws.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(resolve_shell_cwd(&ws, Some("sub")).is_ok());
        assert!(resolve_shell_cwd(&ws, Some("..")).is_err());
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn schema_defaults_to_45s_and_warns_against_recursive_scans() {
        assert_eq!(SHELL_TIMEOUT, Duration::from_secs(45));
        assert_eq!(SHELL_MAX_TIMEOUT_SECS, 600);
        let schema = WindowsShellCommandTool.schema();
        let timeout_desc = schema.parameters["properties"]["timeout_seconds"]["description"]
            .as_str()
            .unwrap_or("");
        assert!(
            timeout_desc.contains("default 45"),
            "timeout_seconds description should state default 45: {timeout_desc}"
        );
        assert!(
            timeout_desc.contains("600"),
            "timeout_seconds description should keep 600s max: {timeout_desc}"
        );
        let desc = &schema.description;
        assert!(
            desc.contains("Get-ChildItem"),
            "schema description should warn against broad recursive Get-ChildItem: {desc}"
        );
        assert!(
            desc.contains("Desktop")
                && desc.contains("AppData")
                && desc.contains("Program Files")
                && desc.contains("drive roots"),
            "schema description should name expensive scan roots: {desc}"
        );
        assert!(
            !desc.contains(".lnk")
                && !desc.contains("App Paths")
                && !desc.contains("Uninstall")
                && !desc.contains("Start Menu"),
            "schema description must not invite PowerShell app/shortcut/registry discovery: {desc}"
        );
        assert!(
            desc.contains("NEVER use PowerShell")
                && desc.contains("Start-Process")
                && desc.contains("Get-Process")
                && desc.contains("Add-Type")
                && desc.contains("WScript.Shell")
                && desc.contains("SendKeys")
                && desc.contains("-Verb RunAs"),
            "schema description should explicitly forbid PowerShell GUI/input/elevation workarounds: {desc}"
        );
        assert!(
            desc.contains("desktop_observe")
                && desc.contains("desktop_act")
                && desc.contains("desktop_launch_app")
                && desc.contains("desktop_list_windows")
                && desc.contains("desktop_window")
                && desc.contains("desktop_ui_action"),
            "schema description should redirect GUI tasks to desktop_* tools: {desc}"
        );
        assert!(
            desc.contains("bg_start")
                && desc.contains("calculate")
                && desc.contains("gestu-widget"),
            "schema description should keep daemon/math/chart redirects: {desc}"
        );
    }

    #[cfg(windows)]
    fn make_unsandboxed_ctx(ws: PathBuf) -> ToolContext {
        let settings = gestu_storage::settings::AppSettings::new(Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        settings.set_full_access_mode(true);
        settings.set_shell_sandbox_mode("off");
        ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some(format!("conv-{}", uuid::Uuid::new_v4())),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(gestu_storage::MemoryStore::new(settings.clone())),
            task_store: Arc::new(gestu_storage::TaskStore::new(settings.clone())),
            commitment_store: Arc::new(gestu_storage::CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(gestu_storage::TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        }
    }

    #[cfg(windows)]
    fn is_process_alive(pid: u32) -> bool {
        use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code).is_ok();
            let _ = CloseHandle(handle);
            ok && code == STILL_ACTIVE.0 as u32
        }
    }

    #[cfg(windows)]
    fn terminate_pid(pid: u32) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(handle, 1);
                let _ = CloseHandle(handle);
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn progress_preference_suppresses_clixml_stderr_noise() {
        let ws =
            std::env::temp_dir().join(format!("gestu-ps-progress-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_unsandboxed_ctx(ws.clone());

        let res = WindowsShellCommandTool
            .execute(
                json!({
                    "command": "Write-Progress -Activity 'Init' -Status 'Preparing modules for first use.' -PercentComplete 50; Write-Output \"PREF=$ProgressPreference\"",
                    "sandbox": "off",
                    "timeout_seconds": 15
                }),
                &ctx,
            )
            .await;

        let _ = std::fs::remove_dir_all(&ws);
        assert_eq!(res["success"], true, "unexpected result: {res}");
        let stdout = res["stdout"].as_str().unwrap_or("");
        let stderr = res["stderr"].as_str().unwrap_or("");
        assert!(
            stdout.contains("PREF=SilentlyContinue"),
            "expected SilentlyContinue ProgressPreference, got stdout: {stdout:?}"
        );
        assert!(
            !stderr.contains("CLIXML") && !stderr.contains("Preparing modules"),
            "expected no CLIXML progress noise in stderr, got: {stderr:?}"
        );
        assert!(
            stderr.trim().is_empty(),
            "expected clean stderr, got: {stderr:?}"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn unsandboxed_grandchild_inheriting_pipes_does_not_hang_after_powershell_exits() {
        let ws =
            std::env::temp_dir().join(format!("gestu-ps-pipe-inh-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_unsandboxed_ctx(ws.clone());

        let started = std::time::Instant::now();
        let res = WindowsShellCommandTool
            .execute(
                json!({
                    "command": "$p = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 25' -NoNewWindow -PassThru; Write-Output \"CHILD_PID=$($p.Id)\"; Write-Output 'PARENT_DONE'",
                    "sandbox": "off",
                    "timeout_seconds": 20
                }),
                &ctx,
            )
            .await;
        let elapsed = started.elapsed();

        let stdout = res["stdout"].as_str().unwrap_or("");
        let child_pid = stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("CHILD_PID="))
            .and_then(|s| s.trim().parse::<u32>().ok());
        let child_alive_after_exit = child_pid.map(is_process_alive).unwrap_or(false);

        // Clean up the detached child immediately so no orphan survives and blocking pipe
        // readers unblock before test runtime teardown.
        if let Some(pid) = child_pid {
            terminate_pid(pid);
        }
        let _ = std::fs::remove_dir_all(&ws);

        assert_eq!(res["success"], true, "unexpected result: {res}");
        assert!(
            stdout.contains("PARENT_DONE"),
            "expected collected parent stdout, got: {stdout:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "command hung waiting on inherited pipe instead of returning promptly: elapsed={elapsed:?}"
        );
        assert!(
            child_pid.is_some(),
            "expected grandchild PID in stdout, got: {stdout:?}"
        );
        assert!(
            child_alive_after_exit,
            "detached child should remain alive after normal PowerShell exit"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn unsandboxed_timeout_kills_process_tree_and_returns_timeout_error() {
        let ws =
            std::env::temp_dir().join(format!("gestu-ps-timeout-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_unsandboxed_ctx(ws.clone());
        let pid_file = ws.join("child.pid");

        let res = WindowsShellCommandTool
            .execute(
                json!({
                    "command": "$p = Start-Process -FilePath cmd.exe -ArgumentList '/c','ping','-n','30','127.0.0.1' -WindowStyle Hidden -PassThru; [System.IO.File]::WriteAllText('child.pid', $p.Id.ToString()); Start-Sleep -Seconds 30",
                    "sandbox": "off",
                    "timeout_seconds": 3
                }),
                &ctx,
            )
            .await;

        assert_eq!(res["success"], false, "expected timeout failure: {res}");
        assert_eq!(
            res["error"].as_str(),
            Some("Command timed out after 3s"),
            "unexpected timeout error: {res}"
        );

        let child_pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild PID file should have been written before timeout")
            .trim()
            .parse()
            .expect("grandchild PID should be numeric");

        let mut alive = is_process_alive(child_pid);
        for _ in 0..20 {
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            alive = is_process_alive(child_pid);
        }
        if alive {
            terminate_pid(child_pid);
        }
        let _ = std::fs::remove_dir_all(&ws);

        assert!(
            !alive,
            "grandchild pid {child_pid} survived command timeout; process tree was not terminated"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn unsandboxed_drop_before_completion_kills_process_tree() {
        let ws = std::env::temp_dir().join(format!("gestu-ps-drop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_unsandboxed_ctx(ws.clone());
        let pid_file = ws.join("child.pid");

        let child_pid: u32 = {
            let fut = WindowsShellCommandTool.execute(
                json!({
                    "command": "$p = Start-Process -FilePath cmd.exe -ArgumentList '/c','ping','-n','30','127.0.0.1' -WindowStyle Hidden -PassThru; [System.IO.File]::WriteAllText('child.pid', $p.Id.ToString()); Start-Sleep -Seconds 30",
                    "sandbox": "off",
                    "timeout_seconds": 30
                }),
                &ctx,
            );
            tokio::pin!(fut);

            let wait_for_pid = async {
                loop {
                    if let Ok(raw) = std::fs::read_to_string(&pid_file)
                        && let Ok(pid) = raw.trim().parse::<u32>()
                    {
                        return pid;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };

            tokio::select! {
                _ = &mut fut => panic!("command finished unexpectedly before cancellation"),
                pid = tokio::time::timeout(Duration::from_secs(10), wait_for_pid) => {
                    pid.expect("timed out waiting for grandchild PID file")
                }
            }
            // `fut` is dropped here before `child.wait()` completes.
        };

        let mut alive = is_process_alive(child_pid);
        for _ in 0..20 {
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            alive = is_process_alive(child_pid);
        }
        if alive {
            terminate_pid(child_pid);
        }
        let _ = std::fs::remove_dir_all(&ws);

        assert!(
            !alive,
            "grandchild pid {child_pid} survived future cancellation/drop; drop guard did not terminate job"
        );
    }
}
