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

const MAX_OUTPUT_CHARS: usize = 15_000;
const MAX_STDERR_CHARS: usize = MAX_OUTPUT_CHARS / 2;
const MAX_STDOUT_BYTES: usize = MAX_OUTPUT_CHARS * 4;
const MAX_STDERR_BYTES: usize = MAX_STDERR_CHARS * 4;
const SHELL_TIMEOUT: Duration = Duration::from_secs(60);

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

async fn read_capped_opt<R: AsyncRead + Unpin>(
    reader: Option<R>,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    match reader {
        Some(r) => read_capped_stream(r, max_bytes).await,
        None => (Vec::new(), false),
    }
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `-EncodedCommand`.
pub fn encode_powershell_utf16le(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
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

pub struct WindowsShellCommandTool;

impl Tool for WindowsShellCommandTool {
    fn id(&self) -> &'static str { "execute_shell_command" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Execute a PowerShell command in the active workspace directory (the dispatch's workspace root; 60s timeout, 15k output cap). Only for real system or workspace tasks — do NOT use for arithmetic (use `calculate`) or for calculators/charts (emit a `gestu-widget`).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "PowerShell command or script" },
                    "as_root": { "type": "boolean", "description": "Whether elevated/admin privileges are required" },
                    "timeout_seconds": { "type": "integer", "description": "Optional timeout (1..120s, default 60s)" }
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

            let as_root = args.get("as_root").and_then(|v| v.as_bool()).unwrap_or(false);
            if as_root {
                let allowed = match &ctx.gates {
                    Some(g) => {
                        g.root
                            .authorize(cmd_str, ctx.unattended, Utc::now().timestamp_millis())
                            .await
                    }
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
                            ("Workspace".into(), ctx.workspace_dir.display().to_string()),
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
                .map(|s| Duration::from_secs(s.clamp(1, 120)))
                .unwrap_or(SHELL_TIMEOUT);

            let _ = std::fs::create_dir_all(&ctx.workspace_dir);
            let encoded = encode_powershell_utf16le(cmd_str);

            let mut proc = Command::new("powershell.exe");
            proc.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
                .current_dir(&ctx.workspace_dir)
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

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
                let out_fut = read_capped_opt(stdout_pipe, MAX_STDOUT_BYTES);
                let err_fut = read_capped_opt(stderr_pipe, MAX_STDERR_BYTES);
                tokio::join!(wait_fut, out_fut, err_fut)
            })
            .await;

            match wait_res {
                Ok((Ok(status), (out_bytes, out_byte_trunc), (err_bytes, err_byte_trunc))) => {
                    let stdout = String::from_utf8_lossy(&out_bytes);
                    let stderr = String::from_utf8_lossy(&err_bytes);
                    let mut out_chars = stdout.chars();
                    let capped_stdout: String = out_chars.by_ref().take(MAX_OUTPUT_CHARS).collect();
                    let stdout_truncated = out_byte_trunc || out_chars.next().is_some();

                    let mut err_chars = stderr.chars();
                    let capped_stderr: String = err_chars.by_ref().take(MAX_STDERR_CHARS).collect();
                    let stderr_truncated = err_byte_trunc || err_chars.next().is_some();

                    let exit_code = status.code().unwrap_or(-1);
                    json!({
                        "success": status.success(),
                        "exit_code": exit_code,
                        "stdout": capped_stdout,
                        "stderr": capped_stderr,
                        "stdout_truncated": stdout_truncated,
                        "stderr_truncated": stderr_truncated,
                        "workspace": ctx.workspace_dir.display().to_string(),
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
