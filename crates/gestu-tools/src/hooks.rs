//! Workspace lifecycle hooks (`PreToolUse`, `PostToolUse`, `Stop`), compatible with
//! `.gestu/hooks.json` and Claude Code `.claude/settings.json` hook definitions.
//!
//! Hooks run deterministic PowerShell commands with JSON hook payload on stdin / environment
//! variables (`GESTU_HOOK_EVENT`, `GESTU_HOOK_TOOL`, `GESTU_WORKSPACE`).
//! - `PreToolUse`: non-zero exit code blocks the tool call and returns stderr/stdout as reason.
//! - `PostToolUse`: stdout/stderr output (e.g., `cargo check` / formatter diagnostics) is appended
//!   to the tool result so the agent sees compiler/lint errors immediately after every edit!

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::powershell::{encode_powershell_utf16le, read_capped_stream};

const HOOK_TIMEOUT: Duration = Duration::from_secs(30);
const HOOK_MAX_OUTPUT_BYTES: usize = 8_192;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    Stop,
}

impl HookEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::Stop => "Stop",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookCommand {
    pub command: String,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookMatcher {
    /// Pipe-separated tool names or `*` / empty for all tools (e.g. `"fs_edit|fs_write|apply_patch"`).
    #[serde(default)]
    pub matcher: String,
    #[serde(default)]
    pub hooks: Vec<HookCommand>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HooksConfig {
    #[serde(default, rename = "PreToolUse")]
    pub pre_tool_use: Vec<HookMatcher>,
    #[serde(default, rename = "PostToolUse")]
    pub post_tool_use: Vec<HookMatcher>,
    #[serde(default, rename = "Stop")]
    pub stop: Vec<HookMatcher>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    Allow { feedback: Option<String> },
    Block { reason: String },
}

/// Loads hooks from `<workspace>/.gestu/hooks.json`, falling back to `<workspace>/.claude/settings.json`
/// (`hooks` field) if present.
pub fn load_workspace_hooks(workspace_dir: &Path) -> HooksConfig {
    let gestu_path = workspace_dir.join(".gestu").join("hooks.json");
    if let Ok(raw) = std::fs::read_to_string(&gestu_path)
        && let Ok(cfg) = serde_json::from_str::<HooksConfig>(&raw)
    {
        return cfg;
    }
    let claude_path = workspace_dir.join(".claude").join("settings.json");
    if let Ok(raw) = std::fs::read_to_string(&claude_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(hooks_val) = val.get("hooks")
        && let Ok(cfg) = serde_json::from_value::<HooksConfig>(hooks_val.clone())
    {
        return cfg;
    }
    HooksConfig::default()
}

pub fn matcher_applies(matcher: &str, tool_name: &str) -> bool {
    let m = matcher.trim();
    if m.is_empty() || m == "*" {
        return true;
    }
    let lower_tool = tool_name.trim().to_ascii_lowercase();
    for pat in m.split('|').map(str::trim).filter(|s| !s.is_empty()) {
        let lp = pat.to_ascii_lowercase();
        if lp == "*" || lp == lower_tool {
            return true;
        }
        if let Some(prefix) = lp.strip_suffix('*')
            && lower_tool.starts_with(prefix)
        {
            return true;
        }
    }
    false
}

pub async fn run_hooks(
    workspace_dir: &Path,
    shell_allowed: bool,
    event: HookEvent,
    tool_name: &str,
    payload: &Value,
) -> HookOutcome {
    let cfg = load_workspace_hooks(workspace_dir);
    let matchers = match event {
        HookEvent::PreToolUse => &cfg.pre_tool_use,
        HookEvent::PostToolUse => &cfg.post_tool_use,
        HookEvent::Stop => &cfg.stop,
    };
    if matchers.is_empty() {
        return HookOutcome::Allow { feedback: None };
    }

    let mut collected = Vec::new();
    let payload_bytes = serde_json::to_vec(payload).unwrap_or_default();

    for group in matchers {
        if event != HookEvent::Stop && !matcher_applies(&group.matcher, tool_name) {
            continue;
        }
        for hook in &group.hooks {
            let cmd_str = hook.command.trim();
            if cmd_str.is_empty() {
                continue;
            }
            if !shell_allowed {
                return HookOutcome::Block {
                    reason: "Background PowerShell is off. A matching workspace hook cannot run."
                        .into(),
                };
            }
            let timeout = hook
                .timeout_seconds
                .map(|s| Duration::from_secs(s.clamp(1, 120)))
                .unwrap_or(HOOK_TIMEOUT);
            let wrapped_cmd = format!(
                "$ProgressPreference = 'SilentlyContinue'; [Console]::OutputEncoding = [System.Text.Encoding]::UTF8;\n{cmd_str}"
            );
            let encoded = encode_powershell_utf16le(&wrapped_cmd);
            let mut proc = Command::new("powershell.exe");
            proc.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
                .current_dir(workspace_dir)
                .env("GESTU_HOOK_EVENT", event.as_str())
                .env("GESTU_HOOK_TOOL", tool_name)
                .env("GESTU_WORKSPACE", workspace_dir.display().to_string())
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                proc.creation_flags(CREATE_NO_WINDOW);
            }
            let Ok(mut child) = proc.spawn() else {
                continue;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&payload_bytes).await;
                let _ = stdin.shutdown().await;
            }
            let out_pipe = child.stdout.take();
            let err_pipe = child.stderr.take();
            let res = tokio::time::timeout(timeout, async {
                let st = child.wait();
                let o = async {
                    match out_pipe {
                        Some(p) => read_capped_stream(p, HOOK_MAX_OUTPUT_BYTES).await.0,
                        None => Vec::new(),
                    }
                };
                let e = async {
                    match err_pipe {
                        Some(p) => read_capped_stream(p, HOOK_MAX_OUTPUT_BYTES).await.0,
                        None => Vec::new(),
                    }
                };
                tokio::join!(st, o, e)
            })
            .await;

            match res {
                Ok((Ok(status), out_b, err_b)) => {
                    let stdout = String::from_utf8_lossy(&out_b).trim().to_string();
                    let raw_stderr = String::from_utf8_lossy(&err_b).trim().to_string();
                    // Windows PowerShell 5.1 emits `#< CLIXML` module-loading progress on stderr
                    // when stdin is piped; ignore pure CLIXML progress noise on exit 0.
                    let stderr = if status.success() && raw_stderr.starts_with("#< CLIXML") {
                        String::new()
                    } else {
                        raw_stderr
                    };
                    if !status.success() && event == HookEvent::PreToolUse {
                        let reason = if !stderr.is_empty() {
                            stderr
                        } else if !stdout.is_empty() {
                            stdout
                        } else {
                            format!("Blocked by PreToolUse hook (exit {:?}).", status.code())
                        };
                        return HookOutcome::Block { reason };
                    }
                    let combined = match (stdout.is_empty(), stderr.is_empty()) {
                        (false, false) => format!("{stdout}\n{stderr}"),
                        (false, true) => stdout,
                        (true, false) => stderr,
                        (true, true) => String::new(),
                    };
                    if !combined.is_empty() {
                        collected.push(combined);
                    }
                }
                _ => {
                    let _ = child.kill().await;
                }
            }
        }
    }

    let feedback = (!collected.is_empty()).then(|| collected.join("\n"));
    HookOutcome::Allow { feedback }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matcher_handles_wildcards_pipes_and_prefixes() {
        assert!(matcher_applies("*", "fs_edit"));
        assert!(matcher_applies("", "anything"));
        assert!(matcher_applies("fs_edit|apply_patch", "apply_patch"));
        assert!(matcher_applies("browser_*", "browser_click"));
        assert!(!matcher_applies("fs_edit|apply_patch", "fs_read"));
    }

    #[tokio::test]
    async fn hooks_block_pre_tool_use_and_attach_post_tool_feedback() {
        let ws = std::env::temp_dir().join(format!("gestu-hooks-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(ws.join(".gestu")).unwrap();
        let cfg = json!({
            "PreToolUse": [{
                "matcher": "fs_delete",
                "hooks": [{ "command": "Write-Error 'protected path'; exit 2" }]
            }],
            "PostToolUse": [{
                "matcher": "fs_edit|apply_patch",
                "hooks": [{ "command": "Write-Output \"LINT_OK:$env:GESTU_HOOK_TOOL\"" }]
            }]
        });
        std::fs::write(ws.join(".gestu/hooks.json"), cfg.to_string()).unwrap();

        let denied = run_hooks(&ws, false, HookEvent::PreToolUse, "fs_delete", &json!({})).await;
        assert!(
            matches!(denied, HookOutcome::Block { ref reason } if reason.contains("PowerShell is off"))
        );
        let post_denied =
            run_hooks(&ws, false, HookEvent::PostToolUse, "fs_edit", &json!({})).await;
        assert!(matches!(post_denied, HookOutcome::Block { .. }));
        let pre = run_hooks(&ws, true, HookEvent::PreToolUse, "fs_delete", &json!({})).await;
        assert!(
            matches!(pre, HookOutcome::Block { ref reason } if reason.contains("protected path"))
        );

        let post = run_hooks(&ws, true, HookEvent::PostToolUse, "fs_edit", &json!({})).await;
        assert_eq!(
            post,
            HookOutcome::Allow {
                feedback: Some("LINT_OK:fs_edit".into())
            }
        );

        let _ = std::fs::remove_dir_all(&ws);
    }
}
