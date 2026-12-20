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
const SHELL_TIMEOUT: Duration = Duration::from_secs(120);
const SHELL_MAX_TIMEOUT_SECS: u64 = 600;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

/// Reads from `reader` preserving both the leading head (25%) and trailing tail (75%) up to
/// `max_bytes` so compiler diagnostics and test-failure summaries at the end of noisy build logs
/// are never discarded.
pub(crate) async fn read_head_tail_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (Vec<u8>, bool, usize) {
    if max_bytes == 0 {
        let mut buf = [0u8; 4096];
        let mut dropped = 0usize;
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => dropped = dropped.saturating_add(n),
            }
        }
        return (Vec::new(), dropped > 0, dropped);
    }

    let head_budget = (max_bytes / 4).max(1024).min(max_bytes);
    let tail_budget = max_bytes.saturating_sub(head_budget);
    let mut head = Vec::with_capacity(head_budget.min(8192));
    let mut tail: std::collections::VecDeque<u8> =
        std::collections::VecDeque::with_capacity(tail_budget.min(8192));
    let mut buf = [0u8; 8192];
    let mut total_bytes = 0usize;
    let mut truncated = false;
    let count = crate::progress::current();

    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                total_bytes = total_bytes.saturating_add(n);
                count.add(n);
                let mut slice = &buf[..n];
                if head.len() < head_budget {
                    let take = (head_budget - head.len()).min(slice.len());
                    head.extend_from_slice(&slice[..take]);
                    slice = &slice[take..];
                }
                if !slice.is_empty() && tail_budget > 0 {
                    if slice.len() > tail_budget {
                        tail.clear();
                        tail.extend(&slice[slice.len() - tail_budget..]);
                        truncated = true;
                    } else {
                        let overflow = (tail.len() + slice.len()).saturating_sub(tail_budget);
                        if overflow > 0 {
                            tail.drain(..overflow);
                            truncated = true;
                        }
                        tail.extend(slice);
                    }
                } else if !slice.is_empty() {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }

    if !truncated {
        head.extend(tail.into_iter());
        return (head, false, total_bytes);
    }

    let omitted = total_bytes.saturating_sub(head.len() + tail.len());
    let marker = format!(
        "\n\n... [{omitted} bytes omitted from middle of output; tail preserved below] ...\n\n"
    );
    let mut combined = Vec::with_capacity(head.len() + marker.len() + tail.len());
    combined.extend_from_slice(&head);
    combined.extend_from_slice(marker.as_bytes());
    combined.extend(tail.into_iter());
    (combined, true, total_bytes)
}

async fn read_head_tail_opt<R: AsyncRead + Unpin>(
    reader: Option<R>,
    max_bytes: usize,
) -> (Vec<u8>, bool, usize) {
    match reader {
        Some(r) => read_head_tail_stream(r, max_bytes).await,
        None => (Vec::new(), false, 0),
    }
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
            description: "Run a PowerShell command in the workspace (AppContainer sandbox by default; network blocked unless FullAccess or `allow_network`). Use `bg_start` for daemons, `calculate` for math, `gestu-widget` for charts.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "PowerShell command" },
                    "cwd": { "type": "string", "description": "Workspace subdir" },
                    "env": { "type": "object", "description": "Env vars (string values)" },
                    "sandbox": { "type": "string", "enum": ["auto", "workspace-write", "read-only", "off"], "description": "Sandbox mode (default 'auto')" },
                    "allow_network": { "type": "boolean", "description": "Allow outbound network in sandbox (default false)" },
                    "as_root": { "type": "boolean", "description": "Run elevated/admin" },
                    "timeout_seconds": { "type": "integer", "description": "Timeout 1..600s (default 120)" }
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
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8;\n\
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

            if let Some(pid) = child.id()
                && let Some(attach) = &ctx.attach_child_pid
            {
                attach(pid);
            }

            let stdout_pipe = child.stdout.take();
            let stderr_pipe = child.stderr.take();

            let wait_res = tokio::time::timeout(timeout, async {
                let wait_fut = child.wait();
                let out_fut = read_head_tail_opt(stdout_pipe, MAX_STDOUT_BYTES);
                let err_fut = read_head_tail_opt(stderr_pipe, MAX_STDERR_BYTES);
                tokio::join!(wait_fut, out_fut, err_fut)
            })
            .await;

            match wait_res {
                Ok((
                    Ok(status),
                    (out_bytes, out_byte_trunc, _),
                    (err_bytes, err_byte_trunc, _),
                )) => {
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
                Ok((Err(e), _, _)) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    json!({ "success": false, "error": format!("Process error: {e}") })
                }
                Err(_) => {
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
}
