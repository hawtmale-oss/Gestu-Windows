//! Depth-bounded async parallel subagent orchestration & persistent multi-turn workers.
//!
//! Provides both synchronous (`subagent`) and true async parallel multi-agent tools:
//! - `subagent`: Run a single focused child turn and return its result immediately (also persists
//!   its `agent_id` + history so the parent can later continue the conversation via `subagent_message`).
//! - `subagent_spawn`: Non-blocking async launch returning an `agent_id` in milliseconds so the
//!   parent can launch N parallel read-only auditors or isolated git-worktree coders at once.
//! - `subagent_status`: Inspect live state (`running | waiting | completed | failed | killed`),
//!   optionally waiting up to `wait_seconds` with instant notification wakeup.
//! - `subagent_message`: Send a follow-up instruction to an existing subagent preserving its full
//!   multi-turn `ChatMessage` history and isolated worktree (even across app restarts).
//! - `subagent_list`: List all live and disk-persisted subagents for the workspace/app.
//! - `subagent_kill`: Cancel a running subagent immediately and optionally remove its worktree.
//!
//! Host integration mirrors [`crate::browser::BrowserDriver`]: `gestu-app` and `gestu-cli` install
//! a concrete [`SubagentRunner`] via [`install_subagent_runner`] backed by `ChatTurnEngine` +
//! `ScopedExecutor` enforcing `DispatchScope { depth: 1, .. }` (no recursive nesting).

use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::FutureExt;
use gestu_llm::stream::ToolSchema;
use gestu_storage::models::ChatMessage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use crate::browser::{global_browser_driver, sanitize_browser_profile_id};
use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

pub type SubagentFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;

/// How a spawned subagent should be assigned a built-in WebView2 browser profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserProfileChoice {
    /// Default: isolate this worker in its own dedicated `sub-<agent_id>` profile.
    IsolatedPerSubagent,
    /// Explicitly assign a sanitized profile name (e.g. `"research"`, `"work"`).
    Named(String),
    /// Disable browser tools for this subagent.
    Disabled,
}

impl BrowserProfileChoice {
    pub fn resolve(self, agent_id: &str) -> Option<String> {
        match self {
            Self::IsolatedPerSubagent => Some(agent_id.to_string()),
            Self::Named(p) => Some(p),
            Self::Disabled => None,
        }
    }
}

fn parse_browser_profile_arg(args: &Value) -> Result<BrowserProfileChoice, String> {
    let Some(raw) = args
        .get("browser_profile")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(BrowserProfileChoice::IsolatedPerSubagent);
    };
    if matches!(
        raw.to_ascii_lowercase().as_str(),
        "none" | "off" | "false" | "disabled"
    ) {
        return Ok(BrowserProfileChoice::Disabled);
    }
    sanitize_browser_profile_id(raw)
        .map(BrowserProfileChoice::Named)
        .ok_or_else(|| {
            format!(
                "Invalid browser_profile '{raw}'. Use letters, digits, '-' or '_', or 'none' to disable browser access."
            )
        })
}

fn parse_effort_arg(args: &Value) -> Result<Option<String>, String> {
    match args
        .get("effort")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => Ok(None),
        Some(raw) => {
            let lowered = raw.to_ascii_lowercase();
            let normalized = if lowered == "none" {
                "off".to_string()
            } else {
                lowered
            };
            if matches!(
                normalized.as_str(),
                "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            ) {
                Ok(Some(normalized))
            } else {
                Err(format!(
                    "Invalid subagent effort '{raw}'. Expected one of: 'off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'."
                ))
            }
        }
    }
}

fn parse_model_arg(args: &Value) -> Option<String> {
    args.get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_mode_arg(args: &Value) -> Result<String, String> {
    match args
        .get("mode")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => Ok("readonly".to_string()),
        Some(raw) => {
            let lowered = raw.to_ascii_lowercase();
            if matches!(lowered.as_str(), "readonly" | "shell" | "worktree") {
                Ok(lowered)
            } else {
                Err(format!(
                    "Invalid subagent mode '{raw}'. Expected one of: 'readonly', 'shell', 'worktree'."
                ))
            }
        }
    }
}

fn resolve_subagent_workspace(args: &Value, ctx: &ToolContext) -> Result<PathBuf, String> {
    let Some(raw) = args
        .get("workspace")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(ctx.workspace_dir.clone());
    };
    let candidate = PathBuf::from(raw);
    let resolved = if candidate.is_absolute() {
        candidate
    } else {
        ctx.workspace_dir.join(candidate)
    };
    if !resolved.is_dir() {
        return Err(format!(
            "Requested subagent workspace '{}' does not exist or is not a directory.",
            resolved.display()
        ));
    }
    let canon = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    if ctx.settings.is_full_access_mode() {
        return Ok(canon);
    }
    let mut allowed_roots = vec![ctx.workspace_dir.clone()];
    for sf in ctx.settings.shared_folders() {
        allowed_roots.push(PathBuf::from(sf.path));
    }
    let allowed = allowed_roots.into_iter().any(|root| {
        let root_canon = std::fs::canonicalize(&root).unwrap_or(root);
        canon.starts_with(&root_canon)
    });
    if !allowed {
        return Err(format!(
            "Workspace '{}' is outside the active workspace and configured Shared Folders (grant Shared Folder access or Full Access first).",
            canon.display()
        ));
    }
    Ok(canon)
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected panic".to_string()
    }
}

#[derive(Debug, Clone)]
pub struct SubagentRequest {
    pub background_parent: bool,
    /// Stable identifier of this subagent worker (`sub-<8hex>`).
    pub agent_id: String,
    pub role: String,
    pub prompt: String,
    /// `"readonly"` (default, Safe preset — zero write side effects), `"shell"` (workspace +
    /// PowerShell), or `"worktree"` (Standard preset inside an isolated git worktree branch).
    pub mode: String,
    /// Optional model ID, service ID, or tier alias (`fast`, `balanced`, `strong`) for this worker.
    pub model: Option<String>,
    /// Optional raw thinking/reasoning effort wire string (`off|minimal|low|medium|high|xhigh|max`).
    pub effort: Option<String>,
    pub workspace_dir: PathBuf,
    pub parent_conversation_id: Option<String>,
    /// Dedicated built-in browser profile ID assigned to this worker (`None` disables browser tools).
    pub browser_profile: Option<String>,
    /// Prior multi-turn history when continuing an existing worker via `subagent_message`.
    pub prior_history: Vec<ChatMessage>,
    /// When `true`, `workspace_dir` is already the worker's dedicated worktree; do not create a new one.
    pub reuse_workspace: bool,
    /// Existing branch name if continuing a worktree worker.
    pub existing_branch: Option<String>,
    /// External cancellation channel triggered by `subagent_kill`.
    pub cancel_rx: Option<watch::Receiver<bool>>,
}

pub trait SubagentRunner: Send + Sync {
    fn run(&self, req: SubagentRequest) -> SubagentFuture;
}

static GLOBAL_SUBAGENT_RUNNER: OnceLock<RwLock<Option<Arc<dyn SubagentRunner>>>> = OnceLock::new();

fn runner_slot() -> &'static RwLock<Option<Arc<dyn SubagentRunner>>> {
    GLOBAL_SUBAGENT_RUNNER.get_or_init(|| RwLock::new(None))
}

pub fn install_subagent_runner(runner: Arc<dyn SubagentRunner>) {
    if let Ok(mut guard) = runner_slot().write() {
        *guard = Some(runner);
    }
}

pub fn global_subagent_runner() -> Option<Arc<dyn SubagentRunner>> {
    runner_slot().read().ok().and_then(|g| g.clone())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubagentState {
    Running,
    Completed,
    Failed,
    Killed,
}

impl SubagentState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Killed => "killed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedSubagent {
    pub agent_id: String,
    pub role: String,
    pub mode: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub status: SubagentState,
    pub workspace: String,
    #[serde(default)]
    pub repo_root: Option<String>,
    pub branch: Option<String>,
    #[serde(default)]
    pub browser_profile: Option<String>,
    pub parent_conversation_id: Option<String>,
    pub turns: u32,
    pub total_tool_calls: usize,
    pub total_elapsed_ms: u64,
    pub created_at_ms: i64,
    #[serde(default)]
    pub turn_started_at_ms: i64,
    pub updated_at_ms: i64,
    pub last_prompt: String,
    pub last_summary: Option<String>,
    pub last_error: Option<String>,
    pub changed_files: Option<String>,
    #[serde(default)]
    pub live_tool_calls: usize,
    #[serde(default)]
    pub active_tool: Option<String>,
    #[serde(default)]
    pub last_activity: Option<String>,
    #[serde(default)]
    pub history: Vec<ChatMessage>,
}

/// Lightweight live snapshot of a currently running subagent for UI badges and status checks.
#[derive(Debug, Clone)]
pub struct ActiveSubagentProgress {
    pub agent_id: String,
    pub role: String,
    pub mode: String,
    pub browser_profile: Option<String>,
    pub tool_calls: usize,
    pub active_tool: Option<String>,
    pub last_activity: Option<String>,
    pub elapsed_ms: u64,
    pub parent_conversation_id: Option<String>,
}

impl PersistedSubagent {
    pub fn summary_json(&self) -> Value {
        let turn_start = if self.turn_started_at_ms > 0 {
            self.turn_started_at_ms
        } else {
            self.created_at_ms
        };
        let live_elapsed = if self.status == SubagentState::Running {
            let current_turn_ms = Utc::now()
                .timestamp_millis()
                .saturating_sub(turn_start)
                .max(0) as u64;
            self.total_elapsed_ms.saturating_add(current_turn_ms)
        } else {
            self.total_elapsed_ms
        };
        let tool_calls = if self.status == SubagentState::Running {
            self.total_tool_calls.saturating_add(self.live_tool_calls)
        } else {
            self.total_tool_calls
        };
        json!({
            "agent_id": self.agent_id,
            "role": self.role,
            "mode": self.mode,
            "model": self.model,
            "effort": self.effort,
            "status": self.status.as_str(),
            "workspace": self.workspace,
            "repo_root": self.repo_root,
            "branch": self.branch,
            "browser_profile": self.browser_profile,
            "turns": self.turns,
            "tool_calls": tool_calls,
            "active_tool": self.active_tool,
            "last_activity": self.last_activity,
            "elapsed_ms": live_elapsed,
            "updated_at_ms": self.updated_at_ms,
            "changed_files": self.changed_files,
            "summary": self.last_summary,
            "error": self.last_error,
        })
    }
}

#[derive(Debug, Clone)]
pub struct TeamPeerInfo {
    pub agent_id: String,
    pub role: String,
    pub status: &'static str,
}

/// Live or completed conversation snapshot for a single subagent worker, returned with zero
/// disk I/O for the right-side Subagent Conversations panel.
#[derive(Debug, Clone)]
pub struct SubagentConversationSnapshot {
    pub agent_id: String,
    pub role: String,
    pub mode: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub status: SubagentState,
    pub workspace: String,
    pub branch: Option<String>,
    pub turns: u32,
    pub tool_calls: usize,
    pub elapsed_ms: u64,
    pub active_tool: Option<String>,
    pub last_activity: Option<String>,
    pub last_prompt: String,
    pub last_summary: Option<String>,
    pub last_error: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub live_streaming_text: String,
    pub live_streaming_reasoning: String,
}

struct LiveWorkerHandle {
    record: PersistedSubagent,
    cancel_tx: Option<watch::Sender<bool>>,
    peer_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    notify: Arc<Notify>,
    turn_gen: u64,
    live_messages: Vec<ChatMessage>,
    live_streaming_text: String,
    live_streaming_reasoning: String,
}

impl LiveWorkerHandle {
    fn clear_live_buffers(&mut self) {
        self.live_messages.clear();
        self.live_streaming_text.clear();
        self.live_streaming_reasoning.clear();
    }
}

pub struct SubagentManager {
    workers: Mutex<HashMap<String, LiveWorkerHandle>>,
    on_change: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for SubagentManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SubagentManager {
    pub fn new() -> Self {
        Self {
            workers: Mutex::new(HashMap::new()),
            on_change: RwLock::new(None),
        }
    }

    pub fn global() -> &'static Arc<SubagentManager> {
        static GLOBAL: OnceLock<Arc<SubagentManager>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(SubagentManager::new()))
    }

    /// Attaches a live peer-message inbox channel for a running worker (drained by
    /// `TurnOptions.steering_rx` at loop iteration boundaries and before completion).
    pub fn attach_peer_channel(
        &self,
        agent_id: &str,
    ) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(agent_id) {
            entry.peer_tx = Some(tx);
        }
        rx
    }

    /// Attempts live delivery of a peer message into a running worker's `steering_rx`.
    pub fn deliver_live_peer_message(&self, agent_id: &str, formatted: String) -> bool {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(agent_id)
            .filter(|e| e.record.status == SubagentState::Running)
            .and_then(|e| e.peer_tx.as_ref())
            .is_some_and(|tx| tx.send(formatted).is_ok())
    }

    pub fn parent_conversation_id_for(&self, agent_id: &str) -> Option<String> {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(agent_id)
            .and_then(|e| e.record.parent_conversation_id.clone())
    }

    pub fn role_for(&self, agent_id: &str) -> Option<String> {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(agent_id).map(|e| e.record.role.clone())
    }

    pub fn team_peers_for(&self, team_id: &str) -> Vec<TeamPeerInfo> {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .filter(|e| e.record.parent_conversation_id.as_deref() == Some(team_id))
            .map(|e| TeamPeerInfo {
                agent_id: e.record.agent_id.clone(),
                role: e.record.role.clone(),
                status: e.record.status.as_str(),
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn insert_test_worker(&self, record: PersistedSubagent) {
        let id = record.agent_id.clone();
        self.workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                LiveWorkerHandle {
                    record,
                    cancel_tx: None,
                    peer_tx: None,
                    notify: Arc::new(Notify::new()),
                    turn_gen: 1,
                    live_messages: Vec::new(),
                    live_streaming_text: String::new(),
                    live_streaming_reasoning: String::new(),
                },
            );
    }

    /// Registers a host callback invoked whenever a subagent transitions state or reports
    /// progress so UI banners never freeze on stale `Running` state.
    pub fn set_on_change_callback(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.on_change.write() {
            *guard = Some(cb);
        }
    }

    fn fire_on_change(&self) {
        let cb = self.on_change.read().ok().and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb();
        }
    }

    /// Immediately records a newly created git worktree + primary repo root on a running worker
    /// so even if the worker is killed mid-turn or fails, `subagent_kill(remove_worktree=true)`
    /// knows how to clean up the worktree and `gestu/sub-*` branch.
    pub fn register_worktree(
        &self,
        agent_id: &str,
        worktree_path: &Path,
        repo_root: &Path,
        branch: &str,
        data_dir: &Path,
    ) {
        let snapshot = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(agent_id) {
                entry.record.workspace = worktree_path.display().to_string();
                entry.record.repo_root = Some(repo_root.display().to_string());
                entry.record.branch = Some(branch.to_string());
                entry.record.updated_at_ms = Utc::now().timestamp_millis();
                Some(entry.record.clone())
            } else {
                None
            }
        };
        if let Some(rec) = snapshot {
            Self::persist(data_dir, &rec);
            self.fire_on_change();
        }
    }

    /// Scans persisted `<data_dir>/subagents/*.json` files at app startup and marks any
    /// crash-orphaned `running` records as `failed` so they never stay stuck as ghosts.
    pub fn recover_orphaned_on_startup(&self, data_dir: &Path) -> usize {
        let dir = Self::sessions_dir(data_dir);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return 0;
        };
        let active_ids: std::collections::HashSet<String> = {
            let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            guard.keys().cloned().collect()
        };
        let mut recovered = 0usize;
        let now = Utc::now().timestamp_millis();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(mut rec) = serde_json::from_str::<PersistedSubagent>(&raw) else {
                continue;
            };
            if rec.status == SubagentState::Running && !active_ids.contains(&rec.agent_id) {
                rec.status = SubagentState::Failed;
                rec.updated_at_ms = now;
                rec.live_tool_calls = 0;
                rec.active_tool = None;
                rec.last_activity = None;
                rec.last_error = Some(
                    "Interrupted when Gestu exited before this subagent finished. You can continue it with subagent_message.".into(),
                );
                Self::persist(data_dir, &rec);
                recovered += 1;
            }
        }
        recovered
    }

    /// Cancels every currently running subagent (used during app shutdown).
    pub fn kill_all_running(&self, data_dir: &Path) -> usize {
        let ids: Vec<String> = {
            let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .values()
                .filter(|w| w.record.status == SubagentState::Running)
                .map(|w| w.record.agent_id.clone())
                .collect()
        };
        for id in &ids {
            let _ = self.kill(id, false, data_dir);
        }
        ids.len()
    }

    /// Cancels all running subagents spawned from a specific parent conversation (called when the
    /// user presses Stop on that conversation).
    pub fn kill_for_conversation(&self, conversation_id: &str, data_dir: &Path) -> usize {
        let ids: Vec<String> = {
            let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .values()
                .filter(|w| {
                    w.record.status == SubagentState::Running
                        && w.record.parent_conversation_id.as_deref() == Some(conversation_id)
                })
                .map(|w| w.record.agent_id.clone())
                .collect()
        };
        for id in &ids {
            let _ = self.kill(id, false, data_dir);
        }
        ids.len()
    }

    /// Seeds the live in-memory transcript for a running subagent turn so the right-side Agents
    /// panel immediately displays the user prompt and prior history while the worker executes.
    pub fn begin_live_turn(&self, agent_id: &str, user_msg: ChatMessage) {
        let updated = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(agent_id) {
                entry.live_messages = entry.record.history.clone();
                entry.live_messages.push(user_msg);
                entry.live_streaming_text.clear();
                entry.live_streaming_reasoning.clear();
                true
            } else {
                false
            }
        };
        if updated {
            self.fire_on_change();
        }
    }

    /// Appends a completed message (assistant tool-call, tool result, or reply) to the live
    /// in-memory subagent transcript and clears streaming deltas for the next step.
    pub fn append_live_message(&self, agent_id: &str, msg: ChatMessage) {
        let updated = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(agent_id)
                && entry.record.status == SubagentState::Running
            {
                entry.live_messages.push(msg);
                entry.live_streaming_text.clear();
                entry.live_streaming_reasoning.clear();
                entry.record.updated_at_ms = Utc::now().timestamp_millis();
                true
            } else {
                false
            }
        };
        if updated {
            self.fire_on_change();
        }
    }

    /// Appends live streaming text or reasoning deltas to the in-memory subagent buffer (capped
    /// at 64 KB to keep UI renders snappy).
    pub fn append_live_delta(
        &self,
        agent_id: &str,
        text_delta: Option<&str>,
        reasoning_delta: Option<&str>,
    ) {
        const MAX_LIVE_DELTA_BYTES: usize = 64 * 1024;
        let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(agent_id)
            && entry.record.status == SubagentState::Running
        {
            if let Some(t) = text_delta
                && entry.live_streaming_text.len() < MAX_LIVE_DELTA_BYTES
            {
                entry.live_streaming_text.push_str(t);
            }
            if let Some(r) = reasoning_delta
                && entry.live_streaming_reasoning.len() < MAX_LIVE_DELTA_BYTES
            {
                entry.live_streaming_reasoning.push_str(r);
            }
        }
    }

    /// Returns a zero-disk-I/O conversation snapshot for a single subagent worker.
    pub fn conversation_snapshot(&self, agent_id: &str) -> Option<SubagentConversationSnapshot> {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.get(agent_id)?;
        let rec = &entry.record;
        let turn_start = if rec.turn_started_at_ms > 0 {
            rec.turn_started_at_ms
        } else {
            rec.created_at_ms
        };
        let elapsed_ms = if rec.status == SubagentState::Running {
            let current_turn_ms = Utc::now()
                .timestamp_millis()
                .saturating_sub(turn_start)
                .max(0) as u64;
            rec.total_elapsed_ms.saturating_add(current_turn_ms)
        } else {
            rec.total_elapsed_ms
        };
        let tool_calls = if rec.status == SubagentState::Running {
            rec.total_tool_calls.saturating_add(rec.live_tool_calls)
        } else {
            rec.total_tool_calls
        };
        let messages = if rec.status == SubagentState::Running && !entry.live_messages.is_empty() {
            entry.live_messages.clone()
        } else {
            rec.history.clone()
        };
        Some(SubagentConversationSnapshot {
            agent_id: rec.agent_id.clone(),
            role: rec.role.clone(),
            mode: rec.mode.clone(),
            model: rec.model.clone(),
            effort: rec.effort.clone(),
            status: rec.status.clone(),
            workspace: rec.workspace.clone(),
            branch: rec.branch.clone(),
            turns: rec.turns,
            tool_calls,
            elapsed_ms,
            active_tool: rec.active_tool.clone(),
            last_activity: rec.last_activity.clone(),
            last_prompt: rec.last_prompt.clone(),
            last_summary: rec.last_summary.clone(),
            last_error: rec.last_error.clone(),
            messages,
            live_streaming_text: entry.live_streaming_text.clone(),
            live_streaming_reasoning: entry.live_streaming_reasoning.clone(),
        })
    }

    /// Updates in-memory live progress for a running subagent so `subagent_status` and the UI
    /// show active tool names, tool call counts, and elapsed activity instead of a frozen state.
    pub fn report_progress(
        &self,
        agent_id: &str,
        live_tool_calls: usize,
        active_tool: Option<String>,
        last_activity: Option<String>,
    ) {
        let updated = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(agent_id)
                && entry.record.status == SubagentState::Running
            {
                entry.record.live_tool_calls = live_tool_calls;
                entry.record.active_tool = active_tool;
                if let Some(act) = last_activity {
                    entry.record.last_activity = Some(act);
                }
                entry.record.updated_at_ms = Utc::now().timestamp_millis();
                true
            } else {
                false
            }
        };
        if updated {
            self.fire_on_change();
        }
    }

    /// Fast in-memory check for whether any subagent is currently executing.
    pub fn has_running(&self) -> bool {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .any(|w| w.record.status == SubagentState::Running)
    }

    /// Current-session progress and finished results for one chat. Do not load
    /// transcripts from disk or clone private worker histories on a render.
    pub fn panel_rows(&self, conversation: &str) -> Vec<Value> {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows: Vec<_> = guard
            .values()
            .map(|w| &w.record)
            .filter(|r| r.parent_conversation_id.as_deref() == Some(conversation))
            .collect();
        rows.sort_by_key(|r| {
            (
                r.status != SubagentState::Running,
                std::cmp::Reverse(r.updated_at_ms),
            )
        });
        rows.into_iter()
            .map(PersistedSubagent::summary_json)
            .collect()
    }

    /// Fast in-memory snapshot of currently running subagents (zero disk I/O).
    pub fn active_running(&self) -> Vec<ActiveSubagentProgress> {
        let now_ms = Utc::now().timestamp_millis();
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<ActiveSubagentProgress> = guard
            .values()
            .filter(|w| w.record.status == SubagentState::Running)
            .map(|w| {
                let rec = &w.record;
                let turn_start = if rec.turn_started_at_ms > 0 {
                    rec.turn_started_at_ms
                } else {
                    rec.created_at_ms
                };
                ActiveSubagentProgress {
                    agent_id: rec.agent_id.clone(),
                    role: rec.role.clone(),
                    mode: rec.mode.clone(),
                    browser_profile: rec.browser_profile.clone(),
                    tool_calls: rec.total_tool_calls.saturating_add(rec.live_tool_calls),
                    active_tool: rec.active_tool.clone(),
                    last_activity: rec.last_activity.clone(),
                    elapsed_ms: now_ms.saturating_sub(turn_start).max(0) as u64,
                    parent_conversation_id: rec.parent_conversation_id.clone(),
                }
            })
            .collect();
        list.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        list
    }

    fn sessions_dir(data_dir: &Path) -> PathBuf {
        let dir = data_dir.join("subagents");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn session_file(data_dir: &Path, agent_id: &str) -> Option<PathBuf> {
        let clean: String = agent_id
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if clean.is_empty() || clean != agent_id.trim() {
            return None;
        }
        Some(Self::sessions_dir(data_dir).join(format!("{clean}.json")))
    }

    fn persist(data_dir: &Path, rec: &PersistedSubagent) {
        if let Some(path) = Self::session_file(data_dir, &rec.agent_id)
            && let Ok(bytes) = serde_json::to_vec_pretty(rec)
        {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            } else {
                let _ = std::fs::write(&path, &bytes);
            }
        }
    }

    fn load_from_disk(data_dir: &Path, agent_id: &str) -> Option<PersistedSubagent> {
        let path = Self::session_file(data_dir, agent_id)?;
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    fn apply_run_outcome(
        rec: &mut PersistedSubagent,
        outcome: Result<Value, String>,
        elapsed_ms: u64,
        was_killed: bool,
    ) -> Value {
        rec.updated_at_ms = Utc::now().timestamp_millis();
        rec.total_elapsed_ms = rec.total_elapsed_ms.saturating_add(elapsed_ms);
        rec.live_tool_calls = 0;
        rec.active_tool = None;
        rec.last_activity = None;

        if was_killed {
            rec.status = SubagentState::Killed;
            rec.last_error = Some("Subagent was cancelled by parent.".into());
            return json!({
                "success": false,
                "agent_id": rec.agent_id,
                "status": "killed",
                "error": "Subagent was cancelled by parent.",
            });
        }

        match outcome {
            Ok(mut val) => {
                // Extract internal multi-turn history if runner supplied it, then strip from public JSON.
                if let Some(hist_val) = val.as_object_mut().and_then(|o| o.remove("_history"))
                    && let Ok(parsed) = serde_json::from_value::<Vec<ChatMessage>>(hist_val)
                {
                    rec.history = parsed;
                }
                if let Some(ws) = val.get("workspace").and_then(|v| v.as_str())
                    && !ws.trim().is_empty()
                {
                    rec.workspace = ws.to_string();
                }
                if let Some(rr) = val.get("repo_root").and_then(|v| v.as_str())
                    && !rr.trim().is_empty()
                {
                    rec.repo_root = Some(rr.to_string());
                }
                if let Some(br) = val.get("branch").and_then(|v| v.as_str())
                    && !br.trim().is_empty()
                {
                    rec.branch = Some(br.to_string());
                }
                if let Some(cf) = val.get("changed_files").and_then(|v| v.as_str()) {
                    rec.changed_files = Some(cf.to_string());
                }
                if let Some(tc) = val.get("tool_calls").and_then(|v| v.as_u64()) {
                    rec.total_tool_calls = rec.total_tool_calls.saturating_add(tc as usize);
                }
                let summary = val
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| val.to_string());
                rec.status = SubagentState::Completed;
                rec.turns = rec.turns.saturating_add(1);
                rec.last_summary = Some(summary);
                rec.last_error = None;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("agent_id".into(), json!(rec.agent_id));
                    obj.insert("status".into(), json!("completed"));
                    obj.insert("turns".into(), json!(rec.turns));
                    if let Some(ref bp) = rec.browser_profile {
                        obj.insert("browser_profile".into(), json!(bp));
                    }
                }
                val
            }
            Err(e) => {
                rec.status = SubagentState::Failed;
                rec.last_error = Some(e.clone());
                json!({
                    "success": false,
                    "agent_id": rec.agent_id,
                    "role": rec.role,
                    "mode": rec.mode,
                    "browser_profile": rec.browser_profile,
                    "status": "failed",
                    "error": e,
                })
            }
        }
    }

    /// Runs a synchronous single-turn subagent AND persists its state/history with an `agent_id`
    /// so the parent can later continue it via `subagent_message`.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_sync(
        self: &Arc<Self>,
        runner: Arc<dyn SubagentRunner>,
        role: String,
        prompt: String,
        mode: String,
        model: Option<String>,
        effort: Option<String>,
        workspace_dir: PathBuf,
        parent_conversation_id: Option<String>,
        background_parent: bool,
        browser_profile_choice: BrowserProfileChoice,
        data_dir: PathBuf,
    ) -> Value {
        let agent_id = format!("sub-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let browser_profile = browser_profile_choice.resolve(&agent_id);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let now = Utc::now().timestamp_millis();
        let notify = Arc::new(Notify::new());
        let expected_gen = 1u64;
        let initial = PersistedSubagent {
            agent_id: agent_id.clone(),
            role: role.clone(),
            mode: mode.clone(),
            model: model.clone(),
            effort: effort.clone(),
            status: SubagentState::Running,
            workspace: workspace_dir.display().to_string(),
            repo_root: None,
            branch: None,
            browser_profile: browser_profile.clone(),
            parent_conversation_id: parent_conversation_id.clone(),
            turns: 0,
            total_tool_calls: 0,
            total_elapsed_ms: 0,
            created_at_ms: now,
            turn_started_at_ms: now,
            updated_at_ms: now,
            last_prompt: prompt.clone(),
            last_summary: None,
            last_error: None,
            changed_files: None,
            live_tool_calls: 0,
            active_tool: None,
            last_activity: Some("Starting…".into()),
            history: Vec::new(),
        };
        Self::persist(&data_dir, &initial);
        {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                agent_id.clone(),
                LiveWorkerHandle {
                    record: initial,
                    cancel_tx: Some(cancel_tx),
                    peer_tx: None,
                    notify: notify.clone(),
                    turn_gen: expected_gen,
                    live_messages: Vec::new(),
                    live_streaming_text: String::new(),
                    live_streaming_reasoning: String::new(),
                },
            );
        }
        self.fire_on_change();

        let start = Instant::now();
        let hook_ws = workspace_dir.clone();
        let hook_data = data_dir.clone();
        let _ = crate::hooks::run_hooks_layered(
            &hook_ws,
            Some(&hook_data),
            true,
            false,
            crate::hooks::HookEvent::SubagentStart,
            &role,
            &json!({ "agent_id": agent_id, "role": role, "mode": mode }),
        )
        .await;
        let outcome = match AssertUnwindSafe(runner.run(SubagentRequest {
            background_parent,
            agent_id: agent_id.clone(),
            role: role.clone(),
            prompt,
            mode: mode.clone(),
            model,
            effort,
            workspace_dir,
            parent_conversation_id,
            browser_profile,
            prior_history: Vec::new(),
            reuse_workspace: false,
            existing_branch: None,
            cancel_rx: Some(cancel_rx.clone()),
        }))
        .catch_unwind()
        .await
        {
            Ok(res) => res,
            Err(payload) => Err(format!(
                "Subagent panicked: {}",
                panic_payload_message(payload)
            )),
        };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        let killed = *cancel_rx.borrow();
        let _ = crate::hooks::run_hooks_layered(
            &hook_ws,
            Some(&hook_data),
            true,
            false,
            crate::hooks::HookEvent::SubagentStop,
            &role,
            &json!({ "agent_id": agent_id, "role": role, "mode": mode, "killed": killed, "elapsed_ms": elapsed_ms }),
        )
        .await;

        let (out, snapshot) = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(&agent_id) {
                if entry.turn_gen == expected_gen && entry.record.status == SubagentState::Running {
                    entry.cancel_tx = None;
                    entry.clear_live_buffers();
                    let v = Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                    (v, Some(entry.record.clone()))
                } else {
                    (
                        json!({
                            "success": false,
                            "agent_id": agent_id,
                            "status": entry.record.status.as_str(),
                            "error": "Subagent was cancelled or superseded before completion."
                        }),
                        None,
                    )
                }
            } else {
                (
                    json!({ "success": false, "agent_id": agent_id, "error": "Subagent entry disappeared" }),
                    None,
                )
            }
        };
        if let Some(rec) = snapshot {
            Self::persist(&data_dir, &rec);
        }
        notify.notify_waiters();
        self.fire_on_change();
        out
    }

    /// Spawns a non-blocking async background subagent immediately and returns its `agent_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_async(
        self: &Arc<Self>,
        runner: Arc<dyn SubagentRunner>,
        role: String,
        prompt: String,
        mode: String,
        model: Option<String>,
        effort: Option<String>,
        workspace_dir: PathBuf,
        parent_conversation_id: Option<String>,
        background_parent: bool,
        browser_profile_choice: BrowserProfileChoice,
        data_dir: PathBuf,
    ) -> Value {
        let agent_id = format!("sub-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let browser_profile = browser_profile_choice.resolve(&agent_id);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let now = Utc::now().timestamp_millis();
        let notify = Arc::new(Notify::new());
        let expected_gen = 1u64;
        let initial = PersistedSubagent {
            agent_id: agent_id.clone(),
            role: role.clone(),
            mode: mode.clone(),
            model: model.clone(),
            effort: effort.clone(),
            status: SubagentState::Running,
            workspace: workspace_dir.display().to_string(),
            repo_root: None,
            branch: None,
            browser_profile: browser_profile.clone(),
            parent_conversation_id: parent_conversation_id.clone(),
            turns: 0,
            total_tool_calls: 0,
            total_elapsed_ms: 0,
            created_at_ms: now,
            turn_started_at_ms: now,
            updated_at_ms: now,
            last_prompt: prompt.clone(),
            last_summary: None,
            last_error: None,
            changed_files: None,
            live_tool_calls: 0,
            active_tool: None,
            last_activity: Some("Starting…".into()),
            history: Vec::new(),
        };
        Self::persist(&data_dir, &initial);
        {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                agent_id.clone(),
                LiveWorkerHandle {
                    record: initial,
                    cancel_tx: Some(cancel_tx),
                    peer_tx: None,
                    notify: notify.clone(),
                    turn_gen: expected_gen,
                    live_messages: Vec::new(),
                    live_streaming_text: String::new(),
                    live_streaming_reasoning: String::new(),
                },
            );
        }
        self.fire_on_change();

        let mgr = Arc::clone(self);
        let aid_bg = agent_id.clone();
        let role_bg = role.clone();
        let mode_bg = mode.clone();
        let model_bg = model.clone();
        let effort_bg = effort.clone();
        let bp_bg = browser_profile.clone();
        let ws_display = workspace_dir.display().to_string();
        tokio::spawn(async move {
            let start = Instant::now();
            let hook_ws = workspace_dir.clone();
            let hook_data = data_dir.clone();
            let _ = crate::hooks::run_hooks_layered(
                &hook_ws,
                Some(&hook_data),
                true,
                false,
                crate::hooks::HookEvent::SubagentStart,
                &role_bg,
                &json!({ "agent_id": aid_bg, "role": role_bg, "mode": mode_bg }),
            )
            .await;
            let outcome = match AssertUnwindSafe(runner.run(SubagentRequest {
                background_parent,
                agent_id: aid_bg.clone(),
                role: role_bg.clone(),
                prompt,
                mode: mode_bg.clone(),
                model: model_bg,
                effort: effort_bg,
                workspace_dir,
                parent_conversation_id,
                browser_profile: bp_bg,
                prior_history: Vec::new(),
                reuse_workspace: false,
                existing_branch: None,
                cancel_rx: Some(cancel_rx.clone()),
            }))
            .catch_unwind()
            .await
            {
                Ok(res) => res,
                Err(payload) => Err(format!(
                    "Subagent panicked: {}",
                    panic_payload_message(payload)
                )),
            };
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let killed = *cancel_rx.borrow();
            let _ = crate::hooks::run_hooks_layered(
                &hook_ws,
                Some(&hook_data),
                true,
                false,
                crate::hooks::HookEvent::SubagentStop,
                &role_bg,
                &json!({ "agent_id": aid_bg, "role": role_bg, "mode": mode_bg, "killed": killed, "elapsed_ms": elapsed_ms }),
            )
            .await;
            let snapshot = {
                let mut guard = mgr.workers.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get_mut(&aid_bg)
                    && entry.turn_gen == expected_gen
                    && entry.record.status == SubagentState::Running
                {
                    entry.cancel_tx = None;
                    entry.clear_live_buffers();
                    let _ = Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                    Some(entry.record.clone())
                } else {
                    None
                }
            };
            if let Some(rec) = snapshot {
                Self::persist(&data_dir, &rec);
            }
            notify.notify_waiters();
            mgr.fire_on_change();
        });

        json!({
            "success": true,
            "agent_id": agent_id,
            "role": role,
            "mode": mode,
            "model": model,
            "effort": effort,
            "browser_profile": browser_profile,
            "status": "running",
            "workspace": ws_display,
            "hint": "Use subagent_status with agent_id (and optional wait_seconds) to collect results, or spawn additional workers in parallel."
        })
    }

    /// Queries a subagent's live or persisted state, optionally waiting up to `wait_seconds` for
    /// a running worker to finish.
    pub async fn status(&self, agent_id: &str, wait_seconds: u64, data_dir: &Path) -> Value {
        let wait_secs = wait_seconds.min(60);
        let deadline = Instant::now() + Duration::from_secs(wait_secs);

        loop {
            let notified_opt = {
                let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get(agent_id) {
                    if entry.record.status != SubagentState::Running
                        || wait_secs == 0
                        || Instant::now() >= deadline
                    {
                        let mut v = entry.record.summary_json();
                        if let Some(o) = v.as_object_mut() {
                            o.insert("success".into(), json!(true));
                        }
                        return v;
                    }
                    // Register waiter BEFORE dropping the lock so a concurrent `notify_waiters()`
                    // can never be lost between state check and `.await`.
                    let mut fut = Box::pin(Arc::clone(&entry.notify).notified_owned());
                    fut.as_mut().enable();
                    Some(fut)
                } else {
                    None
                }
            };

            if let Some(notified) = notified_opt {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    continue;
                }
                let _ = tokio::time::timeout(rem, notified).await;
                continue;
            }

            if let Some(mut persisted) = Self::load_from_disk(data_dir, agent_id) {
                // Disk-only record marked Running means the prior process exited before it finished.
                if persisted.status == SubagentState::Running {
                    persisted.status = SubagentState::Failed;
                    persisted.live_tool_calls = 0;
                    persisted.active_tool = None;
                    persisted.last_activity = None;
                    persisted.last_error =
                        Some("Interrupted when Gestu exited before this subagent finished.".into());
                    Self::persist(data_dir, &persisted);
                }
                let mut v = persisted.summary_json();
                if let Some(o) = v.as_object_mut() {
                    o.insert("success".into(), json!(true));
                    o.insert("restored_from_disk".into(), json!(true));
                }
                return v;
            }

            return json!({
                "success": false,
                "error": format!("Unknown subagent '{agent_id}'. Call subagent_list to see available workers."),
            });
        }
    }

    /// Continues an existing subagent with a follow-up message, preserving its multi-turn
    /// `history` and isolated workspace/worktree (restoring from disk if needed).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_message(
        self: &Arc<Self>,
        runner: Arc<dyn SubagentRunner>,
        agent_id: &str,
        message: String,
        model_override: Option<String>,
        effort_override: Option<String>,
        wait: bool,
        data_dir: PathBuf,
        background_parent: bool,
    ) -> Value {
        let now = Utc::now().timestamp_millis();
        // Load from disk outside the workers lock if not already tracked in memory.
        let disk_fallback = {
            let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            !guard.contains_key(agent_id)
        }
        .then(|| Self::load_from_disk(&data_dir, agent_id))
        .flatten();

        let (rec_snapshot, cancel_rx, notify, expected_gen) = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.contains_key(agent_id) {
                let Some(mut disk_rec) = disk_fallback else {
                    return json!({
                        "success": false,
                        "error": format!("Unknown subagent '{agent_id}'. Call subagent_list to see available workers."),
                    });
                };
                // A disk-only record still marked `Running` is crash-orphaned (it is NOT live
                // in `self.workers`); recover it BEFORE inserting so it can be resumed cleanly
                // instead of poisoning `self.workers` with a permanent zombie.
                if disk_rec.status == SubagentState::Running {
                    disk_rec.status = SubagentState::Failed;
                    disk_rec.live_tool_calls = 0;
                    disk_rec.active_tool = None;
                    disk_rec.last_activity = None;
                }
                guard.insert(
                    agent_id.to_string(),
                    LiveWorkerHandle {
                        record: disk_rec,
                        cancel_tx: None,
                        peer_tx: None,
                        notify: Arc::new(Notify::new()),
                        turn_gen: 0,
                        live_messages: Vec::new(),
                        live_streaming_text: String::new(),
                        live_streaming_reasoning: String::new(),
                    },
                );
            }
            let Some(entry) = guard.get_mut(agent_id) else {
                return json!({
                    "success": false,
                    "error": format!("Unknown subagent '{agent_id}'. Call subagent_list to see available workers."),
                });
            };
            if entry.record.status == SubagentState::Running {
                return json!({
                    "success": false,
                    "agent_id": agent_id,
                    "status": "running",
                    "error": "Subagent is still running its previous turn. Wait with subagent_status before sending a follow-up.",
                });
            }
            let (cancel_tx, cancel_rx) = watch::channel(false);
            entry.turn_gen = entry.turn_gen.saturating_add(1);
            let gen_id = entry.turn_gen;
            if let Some(m) = model_override {
                entry.record.model = Some(m);
            }
            if let Some(ef) = effort_override {
                entry.record.effort = Some(ef);
            }
            entry.record.status = SubagentState::Running;
            entry.record.last_prompt = message.clone();
            entry.record.turn_started_at_ms = now;
            entry.record.updated_at_ms = now;
            entry.record.live_tool_calls = 0;
            entry.record.active_tool = None;
            entry.record.last_activity = Some("Continuing…".into());
            entry.cancel_tx = Some(cancel_tx);
            (
                entry.record.clone(),
                cancel_rx,
                entry.notify.clone(),
                gen_id,
            )
        };
        Self::persist(&data_dir, &rec_snapshot);
        self.fire_on_change();

        let req = SubagentRequest {
            background_parent,
            agent_id: rec_snapshot.agent_id.clone(),
            role: rec_snapshot.role.clone(),
            prompt: message,
            mode: rec_snapshot.mode.clone(),
            model: rec_snapshot.model.clone(),
            effort: rec_snapshot.effort.clone(),
            workspace_dir: PathBuf::from(&rec_snapshot.workspace),
            parent_conversation_id: rec_snapshot.parent_conversation_id.clone(),
            browser_profile: rec_snapshot.browser_profile.clone(),
            prior_history: rec_snapshot.history.clone(),
            reuse_workspace: true,
            existing_branch: rec_snapshot.branch.clone(),
            cancel_rx: Some(cancel_rx.clone()),
        };

        if wait {
            let start = Instant::now();
            let outcome = match AssertUnwindSafe(runner.run(req)).catch_unwind().await {
                Ok(res) => res,
                Err(payload) => Err(format!(
                    "Subagent panicked: {}",
                    panic_payload_message(payload)
                )),
            };
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let killed = *cancel_rx.borrow();
            let (out, snapshot) = {
                let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get_mut(&rec_snapshot.agent_id) {
                    if entry.turn_gen == expected_gen
                        && entry.record.status == SubagentState::Running
                    {
                        entry.cancel_tx = None;
                        entry.clear_live_buffers();
                        let v =
                            Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                        (v, Some(entry.record.clone()))
                    } else {
                        (
                            json!({
                                "success": false,
                                "agent_id": rec_snapshot.agent_id,
                                "status": entry.record.status.as_str(),
                                "error": "Subagent turn was cancelled or superseded before completion."
                            }),
                            None,
                        )
                    }
                } else {
                    (
                        json!({ "success": false, "agent_id": rec_snapshot.agent_id, "error": "Subagent disappeared" }),
                        None,
                    )
                }
            };
            if let Some(rec) = snapshot {
                Self::persist(&data_dir, &rec);
            }
            notify.notify_waiters();
            self.fire_on_change();
            out
        } else {
            let mgr = Arc::clone(self);
            let aid_bg = rec_snapshot.agent_id.clone();
            tokio::spawn(async move {
                let start = Instant::now();
                let outcome = match AssertUnwindSafe(runner.run(req)).catch_unwind().await {
                    Ok(res) => res,
                    Err(payload) => Err(format!(
                        "Subagent panicked: {}",
                        panic_payload_message(payload)
                    )),
                };
                let elapsed_ms = start.elapsed().as_millis() as u64;
                let killed = *cancel_rx.borrow();
                let snapshot = {
                    let mut guard = mgr.workers.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = guard.get_mut(&aid_bg)
                        && entry.turn_gen == expected_gen
                        && entry.record.status == SubagentState::Running
                    {
                        entry.cancel_tx = None;
                        entry.clear_live_buffers();
                        let _ =
                            Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                        Some(entry.record.clone())
                    } else {
                        None
                    }
                };
                if let Some(rec) = snapshot {
                    Self::persist(&data_dir, &rec);
                }
                notify.notify_waiters();
                mgr.fire_on_change();
            });
            json!({
                "success": true,
                "agent_id": rec_snapshot.agent_id,
                "role": rec_snapshot.role,
                "browser_profile": rec_snapshot.browser_profile,
                "status": "running",
                "turns_completed": rec_snapshot.turns,
                "hint": "Follow-up dispatched asynchronously; poll with subagent_status."
            })
        }
    }

    /// Lists all live and persisted subagents (newest first, capped at 30).
    pub fn list(&self, data_dir: &Path) -> Value {
        let mut by_id: HashMap<String, PersistedSubagent> = HashMap::new();
        let dir = Self::sessions_dir(data_dir);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json")
                    && let Ok(raw) = std::fs::read_to_string(&path)
                    && let Ok(rec) = serde_json::from_str::<PersistedSubagent>(&raw)
                {
                    by_id.insert(rec.agent_id.clone(), rec);
                }
            }
        }
        {
            let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            for (id, live) in guard.iter() {
                by_id.insert(id.clone(), live.record.clone());
            }
        }
        let mut list: Vec<PersistedSubagent> = by_id.into_values().collect();
        list.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        list.truncate(30);
        let items: Vec<Value> = list.iter().map(PersistedSubagent::summary_json).collect();
        json!({
            "success": true,
            "count": items.len(),
            "subagents": items,
        })
    }

    /// Cancels a running subagent and optionally removes its isolated git worktree + `gestu/sub-*`
    /// branch. Also closes open tabs in any ephemeral `sub-*` browser profile (without deleting
    /// on-disk profile data, which always requires explicit user approval via `purge_profile`).
    pub fn kill(&self, agent_id: &str, remove_worktree: bool, data_dir: &Path) -> Value {
        let mut target_ws: Option<PathBuf> = None;
        let mut target_repo_root: Option<PathBuf> = None;
        let mut target_branch: Option<String> = None;
        let mut target_browser_profile: Option<String> = None;
        let mut is_worktree = false;
        let mut found = false;
        let mut notify_opt: Option<Arc<Notify>> = None;
        let mut record_to_persist: Option<PersistedSubagent> = None;

        {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(agent_id) {
                found = true;
                entry.turn_gen = entry.turn_gen.saturating_add(1);
                if let Some(tx) = entry.cancel_tx.take() {
                    let _ = tx.send(true);
                }
                if entry.record.history.is_empty() && !entry.live_messages.is_empty() {
                    entry.record.history = std::mem::take(&mut entry.live_messages);
                }
                entry.clear_live_buffers();
                entry.record.status = SubagentState::Killed;
                entry.record.updated_at_ms = Utc::now().timestamp_millis();
                entry.record.live_tool_calls = 0;
                entry.record.active_tool = None;
                entry.record.last_activity = None;
                target_ws = Some(PathBuf::from(&entry.record.workspace));
                target_repo_root = entry.record.repo_root.as_deref().map(PathBuf::from);
                target_branch = entry.record.branch.clone();
                target_browser_profile = entry.record.browser_profile.clone();
                is_worktree = entry.record.mode == "worktree";
                record_to_persist = Some(entry.record.clone());
                notify_opt = Some(entry.notify.clone());
            }
        }
        if let Some(rec) = record_to_persist {
            Self::persist(data_dir, &rec);
        }
        if let Some(n) = notify_opt {
            n.notify_waiters();
        }
        if !found {
            if let Some(mut rec) = Self::load_from_disk(data_dir, agent_id) {
                found = true;
                rec.status = SubagentState::Killed;
                rec.updated_at_ms = Utc::now().timestamp_millis();
                rec.live_tool_calls = 0;
                rec.active_tool = None;
                rec.last_activity = None;
                target_ws = Some(PathBuf::from(&rec.workspace));
                target_repo_root = rec.repo_root.as_deref().map(PathBuf::from);
                target_branch = rec.branch.clone();
                target_browser_profile = rec.browser_profile.clone();
                is_worktree = rec.mode == "worktree";
                Self::persist(data_dir, &rec);
            }
        }
        if !found {
            return json!({ "success": false, "error": format!("Unknown subagent '{agent_id}'.") });
        }
        self.fire_on_change();

        let mut worktree_removed = false;
        let mut branch_deleted = false;
        if remove_worktree
            && is_worktree
            && let Some(wt) = target_ws
        {
            let repo_top = target_repo_root.filter(|p| p.is_dir()).or_else(|| {
                if wt.exists() {
                    crate::git::common_repo_root(&wt).ok()
                } else {
                    None
                }
            });
            if let Some(repo_top) = repo_top {
                if wt.exists() && wt != repo_top {
                    worktree_removed = crate::git::remove_worktree(&repo_top, &wt, true).is_ok();
                }
                if let Some(ref br) = target_branch
                    && br.starts_with("gestu/sub-")
                {
                    branch_deleted = crate::git::delete_branch(&repo_top, br).is_ok();
                }
            }
        }

        // Close open tabs belonging to an ephemeral `sub-*` browser profile without deleting its
        // saved data on disk (purging profile data is destructive and requires explicit user approval).
        let mut browser_tabs_closed = false;
        if let Some(ref prof) = target_browser_profile
            && prof.starts_with("sub-")
            && let Some(driver) = global_browser_driver()
        {
            browser_tabs_closed = true;
            let prof_owned = prof.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = driver.cleanup_profile(&prof_owned, false).await;
                });
            }
        }

        json!({
            "success": true,
            "agent_id": agent_id,
            "status": "killed",
            "worktree_removed": worktree_removed,
            "branch_deleted": branch_deleted,
            "browser_profile": target_browser_profile,
            "browser_tabs_closed": browser_tabs_closed,
        })
    }
}

async fn confirm_worktree_if_needed(
    ctx: &ToolContext,
    mode: &str,
    role: &str,
    prompt: &str,
    workspace_dir: &Path,
) -> bool {
    if !matches!(mode, "worktree" | "shell") || ctx.unattended || ctx.settings.is_full_access_mode()
    {
        return true;
    }
    let Some(gates) = &ctx.gates else {
        return true;
    };
    let mode_label = if mode == "shell" {
        "Workspace + PowerShell"
    } else {
        "Isolated git worktree + PowerShell"
    };
    gates
        .action
        .confirm_action(
            DestructiveActionType::Other,
            format!("Spawn {mode} subagent: {role}"),
            prompt.chars().take(140).collect::<String>(),
            vec![
                ("Role".into(), role.to_string()),
                ("Mode".into(), mode_label.into()),
                ("Workspace".into(), workspace_dir.display().to_string()),
            ],
            role,
            ctx.conversation_id.clone(),
        )
        .await
}

pub struct SubagentTool {
    runner: Option<Arc<dyn SubagentRunner>>,
    manager: Option<Arc<SubagentManager>>,
}

impl SubagentTool {
    pub fn new(runner: Option<Arc<dyn SubagentRunner>>) -> Self {
        Self {
            runner,
            manager: None,
        }
    }
    pub fn with_manager(
        runner: Option<Arc<dyn SubagentRunner>>,
        manager: Arc<SubagentManager>,
    ) -> Self {
        Self {
            runner,
            manager: Some(manager),
        }
    }
}

impl Tool for SubagentTool {
    fn id(&self) -> &'static str {
        "subagent"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Run a child subagent synchronously and return its result + persistent `agent_id` (for `subagent_message`). Use `subagent_spawn` for non-blocking parallel workers.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Short role title (e.g. 'Codebase Explorer')" },
                    "prompt": { "type": "string", "description": "Self-contained task and expected summary" },
                    "mode": { "type": "string", "enum": ["readonly", "shell", "worktree"], "description": "'readonly' (default, read-only + sandboxed PowerShell), 'shell' (workspace + PowerShell), or 'worktree' (isolated git worktree)" },
                    "model": { "type": "string", "description": "Optional model ID, provider ID, or tier alias ('fast', 'balanced', 'strong')" },
                    "effort": { "type": "string", "enum": ["off", "minimal", "low", "medium", "high", "xhigh", "max"], "description": "Optional thinking/reasoning effort override" },
                    "workspace": { "type": "string", "description": "Target directory/repo (default: current workspace)" },
                    "browser_profile": { "type": "string", "description": "Browser profile ID (default: auto `sub-<id>`; 'none' disables browser)" }
                },
                "required": ["role", "prompt"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(runner) = self.runner.clone().or_else(global_subagent_runner) else {
                return json!({
                    "success": false,
                    "error": "Subagent runner is not initialized in this runtime."
                });
            };
            let role = args
                .get("role")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Subagent")
                .to_string();
            let Some(prompt) = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return json!({ "success": false, "error": "'prompt' is required." });
            };
            let mode = match parse_mode_arg(&args) {
                Ok(m) => m,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let model = parse_model_arg(&args);
            let effort = match parse_effort_arg(&args) {
                Ok(ef) => ef,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let workspace_dir = match resolve_subagent_workspace(&args, ctx) {
                Ok(w) => w,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let browser_profile_choice = match parse_browser_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };

            if !confirm_worktree_if_needed(ctx, &mode, &role, &prompt, &workspace_dir).await {
                return json!({
                    "success": false,
                    "error": format!("User declined {mode} subagent.")
                });
            }

            let mgr = self
                .manager
                .clone()
                .unwrap_or_else(|| Arc::clone(SubagentManager::global()));
            mgr.run_sync(
                runner,
                role,
                prompt,
                mode,
                model,
                effort,
                workspace_dir,
                ctx.conversation_id.clone(),
                ctx.unattended,
                browser_profile_choice,
                ctx.data_dir.clone(),
            )
            .await
        })
    }
}

pub struct SubagentSpawnTool {
    runner: Option<Arc<dyn SubagentRunner>>,
    manager: Option<Arc<SubagentManager>>,
}

impl SubagentSpawnTool {
    pub fn new(runner: Option<Arc<dyn SubagentRunner>>) -> Self {
        Self {
            runner,
            manager: None,
        }
    }
    pub fn with_manager(
        runner: Option<Arc<dyn SubagentRunner>>,
        manager: Arc<SubagentManager>,
    ) -> Self {
        Self {
            runner,
            manager: Some(manager),
        }
    }
}

impl Tool for SubagentSpawnTool {
    fn id(&self) -> &'static str {
        "subagent_spawn"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Spawn an async background subagent immediately; returns `agent_id` for `subagent_status` or `subagent_message`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Short role title" },
                    "prompt": { "type": "string", "description": "Self-contained task and expected summary" },
                    "mode": { "type": "string", "enum": ["readonly", "shell", "worktree"], "description": "'readonly' (default), 'shell', or 'worktree'" },
                    "model": { "type": "string", "description": "Optional model ID, provider ID, or tier alias ('fast', 'balanced', 'strong')" },
                    "effort": { "type": "string", "enum": ["off", "minimal", "low", "medium", "high", "xhigh", "max"], "description": "Optional thinking/reasoning effort override" },
                    "workspace": { "type": "string", "description": "Target directory/repo (default: current workspace)" },
                    "browser_profile": { "type": "string", "description": "Browser profile ID (default: auto `sub-<id>`; 'none' disables)" }
                },
                "required": ["role", "prompt"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(runner) = self.runner.clone().or_else(global_subagent_runner) else {
                return json!({
                    "success": false,
                    "error": "Subagent runner is not initialized in this runtime."
                });
            };
            let role = args
                .get("role")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Subagent")
                .to_string();
            let Some(prompt) = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return json!({ "success": false, "error": "'prompt' is required." });
            };
            let mode = match parse_mode_arg(&args) {
                Ok(m) => m,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let workspace_dir = match resolve_subagent_workspace(&args, ctx) {
                Ok(w) => w,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let browser_profile_choice = match parse_browser_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };

            if !confirm_worktree_if_needed(ctx, &mode, &role, &prompt, &workspace_dir).await {
                return json!({
                    "success": false,
                    "error": format!("User declined {mode} subagent.")
                });
            }

            let mgr = self
                .manager
                .clone()
                .unwrap_or_else(|| Arc::clone(SubagentManager::global()));
            mgr.spawn_async(
                runner,
                role,
                prompt,
                mode,
                parse_model_arg(&args),
                match parse_effort_arg(&args) {
                    Ok(ef) => ef,
                    Err(e) => return json!({ "success": false, "error": e }),
                },
                workspace_dir,
                ctx.conversation_id.clone(),
                ctx.unattended,
                browser_profile_choice,
                ctx.data_dir.clone(),
            )
        })
    }
}

pub struct SubagentStatusTool {
    manager: Option<Arc<SubagentManager>>,
}

impl SubagentStatusTool {
    pub fn with_manager(manager: Arc<SubagentManager>) -> Self {
        Self {
            manager: Some(manager),
        }
    }
}

impl Tool for SubagentStatusTool {
    fn id(&self) -> &'static str {
        "subagent_status"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Check status/result of a subagent; optionally wait up to `wait_seconds`."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string" },
                    "wait_seconds": { "type": "integer", "description": "Seconds to wait (0..60, default 15)" }
                },
                "required": ["agent_id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(agent_id) = args
                .get("agent_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "'agent_id' is required." });
            };
            let wait_seconds = args
                .get("wait_seconds")
                .and_then(|v| v.as_u64())
                .unwrap_or(15);
            let mgr = self
                .manager
                .clone()
                .unwrap_or_else(|| Arc::clone(SubagentManager::global()));
            mgr.status(agent_id, wait_seconds, &ctx.data_dir).await
        })
    }
}

pub struct SubagentMessageTool {
    runner: Option<Arc<dyn SubagentRunner>>,
    manager: Option<Arc<SubagentManager>>,
}

impl SubagentMessageTool {
    pub fn with_manager(
        runner: Option<Arc<dyn SubagentRunner>>,
        manager: Arc<SubagentManager>,
    ) -> Self {
        Self {
            runner,
            manager: Some(manager),
        }
    }
}

impl Tool for SubagentMessageTool {
    fn id(&self) -> &'static str {
        "subagent_message"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Send a follow-up message to an existing subagent, preserving its history and worktree.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string" },
                    "message": { "type": "string" },
                    "model": { "type": "string", "description": "Optional model override for this follow-up (defaults to worker's persisted model)" },
                    "effort": { "type": "string", "enum": ["off", "minimal", "low", "medium", "high", "xhigh", "max"], "description": "Optional effort override (defaults to worker's persisted effort)" },
                    "wait": { "type": "boolean", "description": "Wait for reply (default true)" }
                },
                "required": ["agent_id", "message"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(runner) = self.runner.clone().or_else(global_subagent_runner) else {
                return json!({
                    "success": false,
                    "error": "Subagent runner is not initialized in this runtime."
                });
            };
            let Some(agent_id) = args
                .get("agent_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "'agent_id' is required." });
            };
            let Some(message) = args
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return json!({ "success": false, "error": "'message' is required." });
            };
            let model_override = parse_model_arg(&args);
            let effort_override = match parse_effort_arg(&args) {
                Ok(ef) => ef,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(true);
            let mgr = self
                .manager
                .clone()
                .unwrap_or_else(|| Arc::clone(SubagentManager::global()));
            mgr.send_message(
                runner,
                agent_id,
                message,
                model_override,
                effort_override,
                wait,
                ctx.data_dir.clone(),
                ctx.unattended,
            )
            .await
        })
    }
}

pub struct SubagentListTool {
    manager: Option<Arc<SubagentManager>>,
}

impl Tool for SubagentListTool {
    fn id(&self) -> &'static str {
        "subagent_list"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List active, completed, and persisted subagents with their role, mode, status, branch, turn count, and latest summary.".into(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let mgr = self
                .manager
                .clone()
                .unwrap_or_else(|| Arc::clone(SubagentManager::global()));
            mgr.list(&ctx.data_dir)
        })
    }
}

pub struct SubagentKillTool {
    manager: Option<Arc<SubagentManager>>,
}

impl SubagentKillTool {
    pub fn with_manager(manager: Arc<SubagentManager>) -> Self {
        Self {
            manager: Some(manager),
        }
    }
}

impl Tool for SubagentKillTool {
    fn id(&self) -> &'static str {
        "subagent_kill"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Cancel a running subagent and optionally delete its git worktree.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string" },
                    "remove_worktree": { "type": "boolean", "description": "Delete worktree folder (default false)" }
                },
                "required": ["agent_id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(agent_id) = args
                .get("agent_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "'agent_id' is required." });
            };
            let remove_worktree = args
                .get("remove_worktree")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mgr = self
                .manager
                .clone()
                .unwrap_or_else(|| Arc::clone(SubagentManager::global()));
            mgr.kill(agent_id, remove_worktree, &ctx.data_dir)
        })
    }
}

pub fn subagent_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(SubagentTool::new(None)),
        Arc::new(SubagentSpawnTool::new(None)),
        Arc::new(SubagentStatusTool { manager: None }),
        Arc::new(SubagentMessageTool {
            runner: None,
            manager: None,
        }),
        Arc::new(SubagentListTool { manager: None }),
        Arc::new(SubagentKillTool { manager: None }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use gestu_storage::models::{ChatRole, MessagePart};
    use gestu_storage::settings::AppSettings;
    use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};

    struct FakeSubagent {
        delay_ms: u64,
    }
    impl SubagentRunner for FakeSubagent {
        fn run(&self, req: SubagentRequest) -> SubagentFuture {
            let delay = self.delay_ms;
            Box::pin(async move {
                if delay > 0 {
                    if let Some(mut rx) = req.cancel_rx {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                            _ = rx.changed() => {
                                if *rx.borrow() {
                                    return Err("Cancelled".into());
                                }
                            }
                        }
                    } else {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                }
                let mut hist = req.prior_history.clone();
                hist.push(ChatMessage {
                    id: uuid::Uuid::new_v4().to_string(),
                    role: ChatRole::User,
                    parts: vec![MessagePart::Text(req.prompt.clone())],
                    attachments: Vec::new(),
                    ui_submission: None,
                    pending: false,
                    fallback_service_name: None,
                    status_note: false,
                    responses_id: None,
                    timestamp_epoch_ms: Utc::now().timestamp_millis(),
                    stat: None,
                    created_files: Vec::new(),
                });
                let reply = format!(
                    "Turn {} ({}): {} [prior_msgs={}]",
                    (hist.len() + 1) / 2,
                    req.role,
                    req.prompt,
                    req.prior_history.len()
                );
                hist.push(ChatMessage {
                    id: uuid::Uuid::new_v4().to_string(),
                    role: ChatRole::Assistant,
                    parts: vec![MessagePart::Text(reply.clone())],
                    attachments: Vec::new(),
                    ui_submission: None,
                    pending: false,
                    fallback_service_name: None,
                    status_note: false,
                    responses_id: None,
                    timestamp_epoch_ms: Utc::now().timestamp_millis(),
                    stat: None,
                    created_files: Vec::new(),
                });
                Ok(json!({
                    "success": true,
                    "role": req.role,
                    "mode": req.mode,
                    "workspace": req.workspace_dir.display().to_string(),
                    "summary": reply,
                    "tool_calls": 1,
                    "_history": hist,
                }))
            })
        }
    }

    fn make_ctx(dir: &Path) -> ToolContext {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        ToolContext {
            settings: settings.clone(),
            data_dir: dir.to_path_buf(),
            workspace_dir: dir.to_path_buf(),
            conversation_id: Some("conv-parent".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        }
    }

    #[tokio::test]
    async fn subagent_tool_dispatches_readonly_and_worktree() {
        let dir =
            std::env::temp_dir().join(format!("gestu-sub-sync-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = make_ctx(&dir);
        let mgr = Arc::new(SubagentManager::new());
        let tool = SubagentTool::with_manager(Some(Arc::new(FakeSubagent { delay_ms: 0 })), mgr);
        let out = tool
            .execute(
                json!({ "role": "Explorer", "prompt": "List all crates" }),
                &ctx,
            )
            .await;
        assert_eq!(out["success"], true);
        assert_eq!(out["mode"], "readonly");
        assert!(out["agent_id"].as_str().unwrap().starts_with("sub-"));
        assert!(out["summary"].as_str().unwrap().contains("List all crates"));
        assert!(
            out.get("_history").is_none(),
            "internal history must not leak to tool JSON"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn async_parallel_subagents_multi_turn_resume_and_kill() {
        let dir =
            std::env::temp_dir().join(format!("gestu-sub-async-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = make_ctx(&dir);
        let mgr = Arc::new(SubagentManager::new());
        let runner: Arc<dyn SubagentRunner> = Arc::new(FakeSubagent { delay_ms: 60 });

        let spawn = SubagentSpawnTool::with_manager(Some(runner.clone()), mgr.clone());
        let status = SubagentStatusTool::with_manager(mgr.clone());

        // Spawn two workers concurrently (non-blocking).
        let t0 = Instant::now();
        let a = spawn
            .execute(json!({ "role": "Auditor A", "prompt": "Check auth" }), &ctx)
            .await;
        let b = spawn
            .execute(json!({ "role": "Auditor B", "prompt": "Check db" }), &ctx)
            .await;
        assert_eq!(a["status"], "running");
        assert_eq!(b["status"], "running");
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "spawn must be non-blocking"
        );

        let aid = a["agent_id"].as_str().unwrap().to_string();
        let bid = b["agent_id"].as_str().unwrap().to_string();

        // Await both via subagent_status(wait_seconds).
        let (sa, sb) = tokio::join!(
            status.execute(json!({ "agent_id": aid, "wait_seconds": 5 }), &ctx),
            status.execute(json!({ "agent_id": bid, "wait_seconds": 5 }), &ctx),
        );
        assert_eq!(sa["status"], "completed");
        assert_eq!(sb["status"], "completed");
        assert_eq!(sa["turns"], 1);

        // Simulate app restart with a brand new SubagentManager reading ONLY from disk!
        let fresh_mgr = Arc::new(SubagentManager::new());
        let fresh_msg = SubagentMessageTool::with_manager(Some(runner.clone()), fresh_mgr.clone());
        let follow = fresh_msg
            .execute(
                json!({ "agent_id": aid, "message": "Now verify edge cases", "wait": true }),
                &ctx,
            )
            .await;
        assert_eq!(follow["success"], true);
        assert_eq!(follow["turns"], 2);
        assert!(
            follow["summary"].as_str().unwrap().contains("prior_msgs=2"),
            "follow-up after restart must restore prior turn history: {follow}"
        );

        // Spawn a slow worker and kill it immediately.
        let slow_runner: Arc<dyn SubagentRunner> = Arc::new(FakeSubagent { delay_ms: 5_000 });
        let slow_spawn = SubagentSpawnTool::with_manager(Some(slow_runner), mgr.clone());
        let killer = SubagentKillTool::with_manager(mgr.clone());
        let c = slow_spawn
            .execute(
                json!({ "role": "Long Worker", "prompt": "Wait forever" }),
                &ctx,
            )
            .await;
        let cid = c["agent_id"].as_str().unwrap();
        mgr.report_progress(
            cid,
            3,
            Some("memory_recall".into()),
            Some("Checking memories".into()),
        );
        assert!(mgr.has_running());
        let active = mgr.active_running();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].tool_calls, 3);
        assert_eq!(active[0].active_tool.as_deref(), Some("memory_recall"));
        let snap = status
            .execute(json!({ "agent_id": cid, "wait_seconds": 0 }), &ctx)
            .await;
        assert_eq!(snap["tool_calls"], 3);
        assert_eq!(snap["active_tool"], "memory_recall");

        let killed = killer.execute(json!({ "agent_id": cid }), &ctx).await;
        assert_eq!(killed["success"], true);
        assert_eq!(killed["status"], "killed");
        assert!(!mgr.has_running());

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct PanickingSubagent;
    impl SubagentRunner for PanickingSubagent {
        fn run(&self, _req: SubagentRequest) -> SubagentFuture {
            Box::pin(async move {
                panic!("boom in subagent");
            })
        }
    }

    #[tokio::test]
    async fn subagent_validates_mode_recovers_orphans_catches_panics_and_cleans_worktrees() {
        let dir = std::env::temp_dir().join(format!(
            "gestu-sub-robust-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = make_ctx(&dir);
        let mgr = Arc::new(SubagentManager::new());
        let runner: Arc<dyn SubagentRunner> = Arc::new(FakeSubagent { delay_ms: 0 });
        let tool = SubagentTool::with_manager(Some(runner.clone()), mgr.clone());

        // 1. Strict mode validation rejects unknown modes instead of silent fallback.
        let bad_mode = tool
            .execute(
                json!({ "role": "Bad", "prompt": "hi", "mode": "yolo" }),
                &ctx,
            )
            .await;
        assert_eq!(bad_mode["success"], false);
        assert!(
            bad_mode["error"]
                .as_str()
                .unwrap()
                .contains("Invalid subagent mode")
        );

        // 2. Default browser_profile assigns isolated `sub-<id>`; `"none"` disables it.
        let isolated = tool
            .execute(
                json!({ "role": "Web Researcher", "prompt": "check docs" }),
                &ctx,
            )
            .await;
        assert_eq!(isolated["success"], true);
        assert_eq!(isolated["browser_profile"], isolated["agent_id"]);

        let no_browser = tool
            .execute(
                json!({ "role": "Pure Reader", "prompt": "check code", "browser_profile": "none" }),
                &ctx,
            )
            .await;
        assert_eq!(no_browser["success"], true);
        assert!(no_browser.get("browser_profile").is_none());

        // 3. Panicking runner cleanly marks subagent Failed instead of hanging forever.
        let panic_spawn =
            SubagentSpawnTool::with_manager(Some(Arc::new(PanickingSubagent)), mgr.clone());
        let p_out = panic_spawn
            .execute(json!({ "role": "Crashy", "prompt": "crash" }), &ctx)
            .await;
        let pid = p_out["agent_id"].as_str().unwrap();
        let p_stat = mgr.status(pid, 5, &dir).await;
        assert_eq!(p_stat["status"], "failed");
        assert!(p_stat["error"].as_str().unwrap().contains("panicked"));

        // 4. Crash-orphaned `running` JSON on disk is recovered cleanly on startup AND resumable.
        let orphan_id = "sub-0rphan11";
        let orphan_rec = PersistedSubagent {
            agent_id: orphan_id.into(),
            role: "Orphan".into(),
            mode: "readonly".into(),
            model: None,
            effort: None,
            status: SubagentState::Running,
            workspace: dir.display().to_string(),
            repo_root: None,
            branch: None,
            browser_profile: Some(orphan_id.into()),
            parent_conversation_id: Some("conv-parent".into()),
            turns: 0,
            total_tool_calls: 0,
            total_elapsed_ms: 0,
            created_at_ms: 1_000,
            turn_started_at_ms: 1_000,
            updated_at_ms: 1_000,
            last_prompt: "interrupted".into(),
            last_summary: None,
            last_error: None,
            changed_files: None,
            live_tool_calls: 2,
            active_tool: Some("fs_read".into()),
            last_activity: Some("reading".into()),
            history: Vec::new(),
        };
        SubagentManager::persist(&dir, &orphan_rec);
        let recovered = mgr.recover_orphaned_on_startup(&dir);
        assert_eq!(recovered, 1);
        let after_rec = mgr.status(orphan_id, 0, &dir).await;
        assert_eq!(after_rec["status"], "failed");
        let resumed = mgr
            .send_message(
                runner.clone(),
                orphan_id,
                "resume now".into(),
                None,
                None,
                true,
                dir.clone(),
                false,
            )
            .await;
        assert_eq!(resumed["success"], true);
        assert_eq!(resumed["status"], "completed");

        // 5. Real git worktree + branch cleanup on Windows via `register_worktree` + `kill(remove_worktree=true)`.
        let repo_dir = dir.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let git_cmd = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo_dir)
                .status()
                .expect("git");
            assert!(st.success(), "git {args:?} failed");
        };
        git_cmd(&["init"]);
        git_cmd(&["config", "user.email", "test@gestu.local"]);
        git_cmd(&["config", "user.name", "Gestu Test"]);
        std::fs::write(repo_dir.join("README.md"), "hello\n").unwrap();
        git_cmd(&["add", "README.md"]);
        git_cmd(&["commit", "-m", "init"]);

        let wt_path = repo_dir.join(".gestu-worktrees").join("sub-wt1");
        let wt_branch = "gestu/sub-wt1";
        crate::git::create_worktree(&repo_dir, &wt_path, wt_branch, None).unwrap();
        assert!(wt_path.exists());

        let wt_agent_id = "sub-wtclean1";
        let wt_rec = PersistedSubagent {
            agent_id: wt_agent_id.into(),
            role: "Coder".into(),
            mode: "worktree".into(),
            model: None,
            effort: None,
            status: SubagentState::Completed,
            workspace: repo_dir.display().to_string(),
            repo_root: None,
            branch: None,
            browser_profile: Some(wt_agent_id.into()),
            parent_conversation_id: Some("conv-parent".into()),
            turns: 1,
            total_tool_calls: 1,
            total_elapsed_ms: 100,
            created_at_ms: 1_000,
            turn_started_at_ms: 1_000,
            updated_at_ms: 1_100,
            last_prompt: "code".into(),
            last_summary: Some("done".into()),
            last_error: None,
            changed_files: None,
            live_tool_calls: 0,
            active_tool: None,
            last_activity: None,
            history: Vec::new(),
        };
        SubagentManager::persist(&dir, &wt_rec);
        // Load into memory via register_worktree-compatible path, or persist with repo_root:
        let wt_rec_registered = PersistedSubagent {
            workspace: wt_path.display().to_string(),
            repo_root: Some(repo_dir.display().to_string()),
            branch: Some(wt_branch.into()),
            ..wt_rec
        };
        SubagentManager::persist(&dir, &wt_rec_registered);

        let kill_res = mgr.kill(wt_agent_id, true, &dir);
        assert_eq!(kill_res["success"], true);
        assert_eq!(kill_res["worktree_removed"], true, "got {kill_res}");
        assert_eq!(kill_res["branch_deleted"], true, "got {kill_res}");
        assert!(!wt_path.exists(), "worktree folder must be removed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn standard_mode_worktree_subagent_retains_write_shell_and_isolated_browser_tools() {
        use crate::dispatch::{DispatchScope, ScopedExecutor};
        use crate::registry::ToolRegistry;
        use gestu_llm::engine::ToolExecutor;
        use gestu_storage::models::SafetyPreset;

        let dir =
            std::env::temp_dir().join(format!("gestu-sub-scope-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ctx = make_ctx(&dir);
        // Standard mode (NOT Full Access) + unattended worktree subagent with isolated browser profile:
        ctx.unattended = true;
        ctx.subagent_mode = Some("worktree".into());
        ctx.browser_profile = Some("sub-12345678".into());

        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let scope = DispatchScope {
            preset: SafetyPreset::Standard,
            root: dir.clone(),
            max_wallclock_s: 300,
            unattended: true,
            depth: 1,
            allow_shell: true,
            allow_browser: true,
        };
        let scoped = ScopedExecutor::new(reg, scope);
        let schemas = scoped.tool_schemas();
        let names: std::collections::HashSet<&str> =
            schemas.iter().map(|s| s.name.as_str()).collect();

        // Bug #1 regression check: Standard-mode worktree subagent MUST retain write/shell/browser tools!
        assert!(
            names.contains("fs_write"),
            "worktree subagent must have fs_write"
        );
        assert!(
            names.contains("apply_patch"),
            "worktree subagent must have apply_patch"
        );
        assert!(
            names.contains("execute_shell_command"),
            "worktree subagent must have execute_shell_command"
        );
        assert!(
            names.contains("browser_navigate"),
            "browser-enabled subagent must have browser_navigate"
        );
        assert!(
            names.contains("browser_tabs"),
            "browser-enabled subagent must have browser_tabs"
        );
        // Depth-1 isolation invariants MUST hold:
        assert!(
            !names.contains("subagent"),
            "subagent must not nest subagent"
        );
        assert!(
            !names.contains("subagent_spawn"),
            "subagent must not nest subagent_spawn"
        );
        assert!(
            !names.contains("desktop_click"),
            "subagent must never get desktop_click"
        );
        assert!(
            !names.contains("send_email"),
            "subagent must never get send_email"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
