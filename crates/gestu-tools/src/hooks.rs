//! Workspace, User, and Managed lifecycle hooks compatible with Claude Code's `hooks` JSON format.
//!
//! Supported events:
//! `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Stop`, `SubagentStart`, `SubagentStop`,
//! `PreCompact`, `SessionStart`, `UserPromptSubmit`, `PermissionRequest`, `Notification`.
//!
//! Tiered loading (later merges after earlier, unless `allowManagedHooksOnly` is set in the
//! managed policy tier, in which case ONLY managed hooks execute):
//! 1. Managed (`%ProgramData%\Gestu\managed-settings.json` `.hooks`)
//! 2. User (`<data_dir>\hooks.json`)
//! 3. Workspace (`<ws>\.gestu\hooks.json`, fallback `<ws>\.claude\settings.json` `.hooks`)
//!
//! Supports both `"command"` (PowerShell) and `"http"` (JSON POST) hook handlers.
//! Command hooks support Claude Code's protocol:
//! - Exit code `2` -> `HookOutcome::Block { reason }`
//! - Exit code `0` with JSON stdout containing `"decision"` (`"allow" | "ask" | "block" | "deny"`),
//!   optional `"reason"`, `"updatedInput"`, and `"additionalContext"` / `"feedback"`.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use gestu_llm::engine::{TurnHookDecision, TurnLifecycleHooks};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::permission_rules::{LayeredPermissionPolicy, managed_settings_path};
use crate::powershell::encode_powershell_utf16le;

const HOOK_TIMEOUT: Duration = Duration::from_secs(30);
const HOOK_MAX_OUTPUT_BYTES: usize = 8 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    Stop,
    SubagentStart,
    SubagentStop,
    PreCompact,
    SessionStart,
    UserPromptSubmit,
    PermissionRequest,
    Notification,
}

impl HookEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::Stop => "Stop",
            Self::SubagentStart => "SubagentStart",
            Self::SubagentStop => "SubagentStop",
            Self::PreCompact => "PreCompact",
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PermissionRequest => "PermissionRequest",
            Self::Notification => "Notification",
        }
    }
}

fn default_hook_type() -> String {
    "command".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookCommand {
    #[serde(default = "default_hook_type", rename = "type")]
    pub r#type: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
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
    #[serde(default, rename = "PostToolUseFailure")]
    pub post_tool_use_failure: Vec<HookMatcher>,
    #[serde(default, rename = "Stop")]
    pub stop: Vec<HookMatcher>,
    #[serde(default, rename = "SubagentStart")]
    pub subagent_start: Vec<HookMatcher>,
    #[serde(default, rename = "SubagentStop")]
    pub subagent_stop: Vec<HookMatcher>,
    #[serde(default, rename = "PreCompact")]
    pub pre_compact: Vec<HookMatcher>,
    #[serde(default, rename = "SessionStart")]
    pub session_start: Vec<HookMatcher>,
    #[serde(default, rename = "UserPromptSubmit")]
    pub user_prompt_submit: Vec<HookMatcher>,
    #[serde(default, rename = "PermissionRequest")]
    pub permission_request: Vec<HookMatcher>,
    #[serde(default, rename = "Notification")]
    pub notification: Vec<HookMatcher>,
}

impl HooksConfig {
    pub fn merge_from(&mut self, other: HooksConfig) {
        self.pre_tool_use.extend(other.pre_tool_use);
        self.post_tool_use.extend(other.post_tool_use);
        self.post_tool_use_failure
            .extend(other.post_tool_use_failure);
        self.stop.extend(other.stop);
        self.subagent_start.extend(other.subagent_start);
        self.subagent_stop.extend(other.subagent_stop);
        self.pre_compact.extend(other.pre_compact);
        self.session_start.extend(other.session_start);
        self.user_prompt_submit.extend(other.user_prompt_submit);
        self.permission_request.extend(other.permission_request);
        self.notification.extend(other.notification);
    }

    pub fn matchers_for(&self, event: HookEvent) -> &[HookMatcher] {
        match event {
            HookEvent::PreToolUse => &self.pre_tool_use,
            HookEvent::PostToolUse => &self.post_tool_use,
            HookEvent::PostToolUseFailure => &self.post_tool_use_failure,
            HookEvent::Stop => &self.stop,
            HookEvent::SubagentStart => &self.subagent_start,
            HookEvent::SubagentStop => &self.subagent_stop,
            HookEvent::PreCompact => &self.pre_compact,
            HookEvent::SessionStart => &self.session_start,
            HookEvent::UserPromptSubmit => &self.user_prompt_submit,
            HookEvent::PermissionRequest => &self.permission_request,
            HookEvent::Notification => &self.notification,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HookOutcome {
    Allow {
        feedback: Option<String>,
        updated_input: Option<Value>,
    },
    Ask {
        reason: String,
        updated_input: Option<Value>,
    },
    Block {
        reason: String,
    },
}

fn load_hooks_from_file(path: &Path) -> Option<HooksConfig> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    if let Some(sub) = val.get("hooks") {
        serde_json::from_value::<HooksConfig>(sub.clone()).ok()
    } else {
        serde_json::from_value::<HooksConfig>(val).ok()
    }
}

/// Loads hooks from `<workspace>/.gestu/hooks.json`, falling back to `<workspace>/.claude/settings.json`
/// (`hooks` field) if present.
pub fn load_workspace_hooks(workspace_dir: &Path) -> HooksConfig {
    if let Some(cfg) = load_hooks_from_file(&workspace_dir.join(".gestu").join("hooks.json")) {
        return cfg;
    }
    if let Some(cfg) = load_hooks_from_file(&workspace_dir.join(".claude").join("settings.json")) {
        return cfg;
    }
    HooksConfig::default()
}

/// Loads layered hooks across managed, user, and workspace tiers. If the managed tier sets
/// `allowManagedHooksOnly: true`, user and workspace hooks are strictly ignored.
pub fn load_layered_hooks(workspace_dir: &Path, data_dir: Option<&Path>) -> HooksConfig {
    let policy = data_dir
        .map(|d| LayeredPermissionPolicy::load(workspace_dir, d))
        .unwrap_or_else(|| LayeredPermissionPolicy::load(workspace_dir, workspace_dir));
    let mut merged = HooksConfig::default();
    if let Some(mp) = managed_settings_path()
        && let Some(mcfg) = load_hooks_from_file(&mp)
    {
        merged.merge_from(mcfg);
    }
    if policy.allow_managed_hooks_only() {
        return merged;
    }
    if let Some(dd) = data_dir
        && let Some(ucfg) = load_hooks_from_file(&dd.join("hooks.json"))
    {
        merged.merge_from(ucfg);
    }
    merged.merge_from(load_workspace_hooks(workspace_dir));
    merged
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

/// Convenience wrapper matching legacy signature (workspace hooks only, HTTP privacy-safe).
pub async fn run_hooks(
    workspace_dir: &Path,
    shell_allowed: bool,
    event: HookEvent,
    tool_name: &str,
    payload: &Value,
) -> HookOutcome {
    run_hooks_layered(
        workspace_dir,
        None,
        shell_allowed,
        false,
        event,
        tool_name,
        payload,
    )
    .await
}

pub async fn run_hooks_layered(
    workspace_dir: &Path,
    data_dir: Option<&Path>,
    shell_allowed: bool,
    total_privacy: bool,
    event: HookEvent,
    tool_name: &str,
    payload: &Value,
) -> HookOutcome {
    let cfg = load_layered_hooks(workspace_dir, data_dir);
    let matchers = cfg.matchers_for(event);
    if matchers.is_empty() {
        return HookOutcome::Allow {
            feedback: None,
            updated_input: None,
        };
    }

    let mut collected = Vec::new();
    let mut updated_input: Option<Value> = None;
    let payload_bytes = serde_json::to_vec(payload).unwrap_or_default();

    let match_by_tool = matches!(
        event,
        HookEvent::PreToolUse
            | HookEvent::PostToolUse
            | HookEvent::PostToolUseFailure
            | HookEvent::PermissionRequest
    );

    for group in matchers {
        if match_by_tool && !matcher_applies(&group.matcher, tool_name) {
            continue;
        }
        for hook in &group.hooks {
            let timeout = hook
                .timeout_seconds
                .map(|s| Duration::from_secs(s.clamp(1, 120)))
                .unwrap_or(HOOK_TIMEOUT);

            let is_http = hook.r#type.eq_ignore_ascii_case("http")
                || (hook.command.trim().is_empty()
                    && hook.url.as_deref().is_some_and(|u| !u.trim().is_empty()));
            if is_http {
                let Some(url_str) = hook.url.as_deref().map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if total_privacy {
                    return HookOutcome::Block {
                        reason: "Blocked HTTP hook under Total Privacy Mode.".into(),
                    };
                }
                if !is_allowed_hook_url(url_str) {
                    return HookOutcome::Block {
                        reason: format!("HTTP hook URL '{url_str}' rejected by SSRF guard."),
                    };
                }
                if let Some(outcome) =
                    run_http_hook(url_str, &hook.headers, payload, timeout, event).await
                {
                    match outcome {
                        HookOutcome::Block { reason } => return HookOutcome::Block { reason },
                        HookOutcome::Ask {
                            reason,
                            updated_input: ui,
                        } => {
                            return HookOutcome::Ask {
                                reason,
                                updated_input: ui.or(updated_input),
                            };
                        }
                        HookOutcome::Allow {
                            feedback,
                            updated_input: ui,
                        } => {
                            if let Some(f) = feedback {
                                collected.push(f);
                            }
                            if let Some(u) = ui {
                                updated_input = Some(u);
                            }
                        }
                    }
                }
                continue;
            }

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
                    let stderr = if status.success() && raw_stderr.starts_with("#< CLIXML") {
                        String::new()
                    } else {
                        raw_stderr
                    };
                    let code = status.code();
                    // Exit code 2 always blocks (Claude Code hook protocol), and any non-zero exit
                    // blocks PreToolUse / UserPromptSubmit / Stop / PreCompact.
                    let block_on_nonzero = matches!(
                        event,
                        HookEvent::PreToolUse
                            | HookEvent::UserPromptSubmit
                            | HookEvent::Stop
                            | HookEvent::PreCompact
                    );
                    if code == Some(2) || (!status.success() && block_on_nonzero) {
                        let reason = if !stderr.is_empty() {
                            stderr
                        } else if !stdout.is_empty() {
                            stdout
                        } else {
                            format!("Blocked by {} hook (exit {:?}).", event.as_str(), code)
                        };
                        return HookOutcome::Block { reason };
                    }
                    if let Some(parsed_outcome) = parse_hook_json_response(&stdout) {
                        match parsed_outcome {
                            HookOutcome::Block { reason } => return HookOutcome::Block { reason },
                            HookOutcome::Ask {
                                reason,
                                updated_input: ui,
                            } => {
                                return HookOutcome::Ask {
                                    reason,
                                    updated_input: ui.or(updated_input),
                                };
                            }
                            HookOutcome::Allow {
                                feedback,
                                updated_input: ui,
                            } => {
                                if let Some(f) = feedback {
                                    collected.push(f);
                                }
                                if let Some(u) = ui {
                                    updated_input = Some(u);
                                }
                            }
                        }
                        continue;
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
    HookOutcome::Allow {
        feedback,
        updated_input,
    }
}

fn parse_hook_json_response(stdout: &str) -> Option<HookOutcome> {
    let trimmed = stdout.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let obj = val.as_object()?;
    let decision = obj
        .get("decision")
        .or_else(|| obj.get("permissionDecision"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase());
    let reason = obj
        .get("reason")
        .or_else(|| obj.get("permissionDecisionReason"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let feedback = obj
        .get("additionalContext")
        .or_else(|| obj.get("feedback"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string);
    let updated_input = obj.get("updatedInput").cloned();

    match decision.as_deref() {
        Some("block" | "deny") => Some(HookOutcome::Block {
            reason: reason.unwrap_or_else(|| "Blocked by hook.".into()),
        }),
        Some("ask") => Some(HookOutcome::Ask {
            reason: reason.unwrap_or_else(|| "Hook requested confirmation.".into()),
            updated_input,
        }),
        Some("allow") => Some(HookOutcome::Allow {
            feedback: feedback.or(reason),
            updated_input,
        }),
        None if feedback.is_some() || updated_input.is_some() => Some(HookOutcome::Allow {
            feedback,
            updated_input,
        }),
        _ => None,
    }
}

fn is_allowed_hook_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let hl = host.to_ascii_lowercase();
    // Explicitly allow loopback for local observability/SIEM daemons, but block cloud metadata.
    if matches!(hl.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        return true;
    }
    if matches!(
        hl.as_str(),
        "169.254.169.254" | "metadata.google.internal" | "metadata.azure.internal"
    ) {
        return false;
    }
    if let Ok(ip) = hl.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => !v4.is_link_local() && !v4.is_unspecified(),
            std::net::IpAddr::V6(v6) => !v6.is_unspecified(),
        };
    }
    true
}

async fn run_http_hook(
    url_str: &str,
    headers: &BTreeMap<String, String>,
    payload: &Value,
    timeout: Duration,
    event: HookEvent,
) -> Option<HookOutcome> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let mut req = client.post(url_str).json(payload);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await.ok()?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if status.as_u16() == 403 || (!status.is_success() && event == HookEvent::PreToolUse) {
        let reason = if body.trim().is_empty() {
            format!("HTTP hook returned {}.", status.as_u16())
        } else {
            body.chars().take(240).collect()
        };
        return Some(HookOutcome::Block { reason });
    }
    if let Some(parsed) = parse_hook_json_response(&body) {
        return Some(parsed);
    }
    let trimmed = body.trim();
    if !trimmed.is_empty() && status.is_success() {
        Some(HookOutcome::Allow {
            feedback: Some(trimmed.chars().take(HOOK_MAX_OUTPUT_BYTES).collect()),
            updated_input: None,
        })
    } else {
        None
    }
}

async fn read_capped_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    let mut truncated = false;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.len());
                if n > remaining {
                    out.extend_from_slice(&buf[..remaining]);
                    truncated = true;
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(_) => break,
        }
    }
    (out, truncated)
}

/// Bridges `gestu_llm::engine::TurnLifecycleHooks` directly to layered workspace/user/managed
/// hooks (`SessionStart`, `UserPromptSubmit`, `PreCompact`, `Stop`).
pub struct WorkspaceTurnHooks {
    workspace_dir: PathBuf,
    data_dir: PathBuf,
    shell_allowed: bool,
    total_privacy: bool,
}

impl WorkspaceTurnHooks {
    pub fn new(
        workspace_dir: PathBuf,
        data_dir: PathBuf,
        shell_allowed: bool,
        total_privacy: bool,
    ) -> Self {
        Self {
            workspace_dir,
            data_dir,
            shell_allowed,
            total_privacy,
        }
    }
}

impl TurnLifecycleHooks for WorkspaceTurnHooks {
    fn on_session_start<'a>(
        &'a self,
        conversation_id: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        Box::pin(async move {
            let outcome = run_hooks_layered(
                &self.workspace_dir,
                Some(&self.data_dir),
                self.shell_allowed,
                self.total_privacy,
                HookEvent::SessionStart,
                "",
                &json!({ "event": "SessionStart", "conversation_id": conversation_id }),
            )
            .await;
            outcome_to_turn_decision(outcome)
        })
    }

    fn on_user_prompt_submit<'a>(
        &'a self,
        prompt: &'a str,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        Box::pin(async move {
            let outcome = run_hooks_layered(
                &self.workspace_dir,
                Some(&self.data_dir),
                self.shell_allowed,
                self.total_privacy,
                HookEvent::UserPromptSubmit,
                "",
                &json!({ "event": "UserPromptSubmit", "prompt": prompt }),
            )
            .await;
            outcome_to_turn_decision(outcome)
        })
    }

    fn on_pre_compact<'a>(
        &'a self,
        kind: &'a str,
        estimated_tokens: usize,
        context_window: usize,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        Box::pin(async move {
            let outcome = run_hooks_layered(
                &self.workspace_dir,
                Some(&self.data_dir),
                self.shell_allowed,
                self.total_privacy,
                HookEvent::PreCompact,
                "",
                &json!({
                    "event": "PreCompact",
                    "kind": kind,
                    "estimated_tokens": estimated_tokens,
                    "context_window": context_window,
                }),
            )
            .await;
            outcome_to_turn_decision(outcome)
        })
    }

    fn on_stop<'a>(
        &'a self,
        final_text: &'a str,
        tool_calls_made: usize,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        Box::pin(async move {
            let outcome = run_hooks_layered(
                &self.workspace_dir,
                Some(&self.data_dir),
                self.shell_allowed,
                self.total_privacy,
                HookEvent::Stop,
                "",
                &json!({
                    "event": "Stop",
                    "final_text": final_text,
                    "tool_calls_made": tool_calls_made,
                }),
            )
            .await;
            outcome_to_turn_decision(outcome)
        })
    }
}

fn outcome_to_turn_decision(outcome: HookOutcome) -> TurnHookDecision {
    match outcome {
        HookOutcome::Allow { feedback, .. } => TurnHookDecision {
            allow: true,
            block_reason: None,
            additional_context: feedback,
        },
        HookOutcome::Ask { reason, .. } | HookOutcome::Block { reason } => TurnHookDecision {
            allow: false,
            block_reason: Some(reason),
            additional_context: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matcher_handles_wildcards_pipes_and_prefixes() {
        assert!(matcher_applies("*", "fs_edit"));
        assert!(matcher_applies("", "anything"));
        assert!(matcher_applies("fs_edit|apply_patch", "apply_patch"));
        assert!(matcher_applies("browser_*", "browser_click"));
        assert!(!matcher_applies("fs_edit|apply_patch", "fs_read"));
    }

    #[test]
    fn parses_json_hook_decisions_and_updated_input() {
        let block = parse_hook_json_response(r#"{"decision":"block","reason":"nope"}"#).unwrap();
        assert_eq!(
            block,
            HookOutcome::Block {
                reason: "nope".into()
            }
        );
        let ask = parse_hook_json_response(
            r#"{"decision":"ask","reason":"review","updatedInput":{"command":"echo safe"}}"#,
        )
        .unwrap();
        assert_eq!(
            ask,
            HookOutcome::Ask {
                reason: "review".into(),
                updated_input: Some(json!({"command":"echo safe"}))
            }
        );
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
            }],
            "Stop": [{
                "hooks": [{ "command": "Write-Output '{\"decision\":\"block\",\"reason\":\"run tests first\"}'" }]
            }]
        });
        std::fs::write(ws.join(".gestu/hooks.json"), cfg.to_string()).unwrap();

        let denied = run_hooks(&ws, false, HookEvent::PreToolUse, "fs_delete", &json!({})).await;
        assert!(
            matches!(denied, HookOutcome::Block { ref reason } if reason.contains("PowerShell is off"))
        );
        let pre = run_hooks(&ws, true, HookEvent::PreToolUse, "fs_delete", &json!({})).await;
        assert!(
            matches!(pre, HookOutcome::Block { ref reason } if reason.contains("protected path"))
        );
        let post = run_hooks(&ws, true, HookEvent::PostToolUse, "fs_edit", &json!({})).await;
        assert_eq!(
            post,
            HookOutcome::Allow {
                feedback: Some("LINT_OK:fs_edit".into()),
                updated_input: None,
            }
        );
        let stop = run_hooks(&ws, true, HookEvent::Stop, "", &json!({})).await;
        assert_eq!(
            stop,
            HookOutcome::Block {
                reason: "run tests first".into()
            }
        );

        let _ = std::fs::remove_dir_all(&ws);
    }
}
