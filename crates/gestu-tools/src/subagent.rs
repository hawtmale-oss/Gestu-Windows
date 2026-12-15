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
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use gestu_llm::stream::ToolSchema;
use gestu_storage::models::ChatMessage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

pub type SubagentFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;

#[derive(Debug, Clone)]
pub struct SubagentRequest {
    /// Stable identifier of this subagent worker (`sub-<8hex>`).
    pub agent_id: String,
    pub role: String,
    pub prompt: String,
    /// `"readonly"` (default, Safe preset — zero write side effects) or `"worktree"` (Standard
    /// preset inside an isolated git worktree branch).
    pub mode: String,
    pub workspace_dir: PathBuf,
    pub parent_conversation_id: Option<String>,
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
    pub status: SubagentState,
    pub workspace: String,
    pub branch: Option<String>,
    pub parent_conversation_id: Option<String>,
    pub turns: u32,
    pub total_tool_calls: usize,
    pub total_elapsed_ms: u64,
    pub created_at_ms: i64,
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
    pub tool_calls: usize,
    pub active_tool: Option<String>,
    pub last_activity: Option<String>,
    pub elapsed_ms: u64,
    pub parent_conversation_id: Option<String>,
}

impl PersistedSubagent {
    pub fn summary_json(&self) -> Value {
        let live_elapsed = if self.status == SubagentState::Running {
            Utc::now()
                .timestamp_millis()
                .saturating_sub(self.created_at_ms)
                .max(0) as u64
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
            "status": self.status.as_str(),
            "workspace": self.workspace,
            "branch": self.branch,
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

struct LiveWorkerHandle {
    record: PersistedSubagent,
    cancel_tx: Option<watch::Sender<bool>>,
    notify: Arc<Notify>,
}

pub struct SubagentManager {
    workers: Mutex<HashMap<String, LiveWorkerHandle>>,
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
        }
    }

    pub fn global() -> &'static Arc<SubagentManager> {
        static GLOBAL: OnceLock<Arc<SubagentManager>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(SubagentManager::new()))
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
        }
    }

    /// Fast in-memory check for whether any subagent is currently executing.
    pub fn has_running(&self) -> bool {
        let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .any(|w| w.record.status == SubagentState::Running)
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
                ActiveSubagentProgress {
                    agent_id: rec.agent_id.clone(),
                    role: rec.role.clone(),
                    mode: rec.mode.clone(),
                    tool_calls: rec.total_tool_calls.saturating_add(rec.live_tool_calls),
                    active_tool: rec.active_tool.clone(),
                    last_activity: rec.last_activity.clone(),
                    elapsed_ms: now_ms.saturating_sub(rec.created_at_ms).max(0) as u64,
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
                    "status": "failed",
                    "error": e,
                })
            }
        }
    }

    /// Runs a synchronous single-turn subagent AND persists its state/history with an `agent_id`
    /// so the parent can later continue it via `subagent_message`.
    pub async fn run_sync(
        self: &Arc<Self>,
        runner: Arc<dyn SubagentRunner>,
        role: String,
        prompt: String,
        mode: String,
        workspace_dir: PathBuf,
        parent_conversation_id: Option<String>,
        data_dir: PathBuf,
    ) -> Value {
        let agent_id = format!("sub-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let now = Utc::now().timestamp_millis();
        let notify = Arc::new(Notify::new());
        let initial = PersistedSubagent {
            agent_id: agent_id.clone(),
            role: role.clone(),
            mode: mode.clone(),
            status: SubagentState::Running,
            workspace: workspace_dir.display().to_string(),
            branch: None,
            parent_conversation_id: parent_conversation_id.clone(),
            turns: 0,
            total_tool_calls: 0,
            total_elapsed_ms: 0,
            created_at_ms: now,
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
                    notify: notify.clone(),
                },
            );
        }

        let start = Instant::now();
        let outcome = runner
            .run(SubagentRequest {
                agent_id: agent_id.clone(),
                role,
                prompt,
                mode,
                workspace_dir,
                parent_conversation_id,
                prior_history: Vec::new(),
                reuse_workspace: false,
                existing_branch: None,
                cancel_rx: Some(cancel_rx.clone()),
            })
            .await;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        let killed = *cancel_rx.borrow();

        let out = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(&agent_id) {
                entry.cancel_tx = None;
                let v = Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                Self::persist(&data_dir, &entry.record);
                v
            } else {
                json!({ "success": false, "agent_id": agent_id, "error": "Subagent entry disappeared" })
            }
        };
        notify.notify_waiters();
        out
    }

    /// Spawns a non-blocking async background subagent immediately and returns its `agent_id`.
    pub fn spawn_async(
        self: &Arc<Self>,
        runner: Arc<dyn SubagentRunner>,
        role: String,
        prompt: String,
        mode: String,
        workspace_dir: PathBuf,
        parent_conversation_id: Option<String>,
        data_dir: PathBuf,
    ) -> Value {
        let agent_id = format!("sub-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let now = Utc::now().timestamp_millis();
        let notify = Arc::new(Notify::new());
        let initial = PersistedSubagent {
            agent_id: agent_id.clone(),
            role: role.clone(),
            mode: mode.clone(),
            status: SubagentState::Running,
            workspace: workspace_dir.display().to_string(),
            branch: None,
            parent_conversation_id: parent_conversation_id.clone(),
            turns: 0,
            total_tool_calls: 0,
            total_elapsed_ms: 0,
            created_at_ms: now,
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
                    notify: notify.clone(),
                },
            );
        }

        let mgr = Arc::clone(self);
        let aid_bg = agent_id.clone();
        let role_bg = role.clone();
        let mode_bg = mode.clone();
        let ws_display = workspace_dir.display().to_string();
        tokio::spawn(async move {
            let start = Instant::now();
            let outcome = runner
                .run(SubagentRequest {
                    agent_id: aid_bg.clone(),
                    role: role_bg,
                    prompt,
                    mode: mode_bg,
                    workspace_dir,
                    parent_conversation_id,
                    prior_history: Vec::new(),
                    reuse_workspace: false,
                    existing_branch: None,
                    cancel_rx: Some(cancel_rx.clone()),
                })
                .await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let killed = *cancel_rx.borrow();
            {
                let mut guard = mgr.workers.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get_mut(&aid_bg) {
                    entry.cancel_tx = None;
                    let _ = Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                    Self::persist(&data_dir, &entry.record);
                }
            }
            notify.notify_waiters();
        });

        json!({
            "success": true,
            "agent_id": agent_id,
            "role": role,
            "mode": mode,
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
            let notify_opt = {
                let guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get(agent_id) {
                    if entry.record.status != SubagentState::Running || wait_secs == 0 || Instant::now() >= deadline {
                        let mut v = entry.record.summary_json();
                        if let Some(o) = v.as_object_mut() {
                            o.insert("success".into(), json!(true));
                        }
                        return v;
                    }
                    Some(entry.notify.clone())
                } else {
                    None
                }
            };

            if let Some(notify) = notify_opt {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    continue;
                }
                let _ = tokio::time::timeout(rem, notify.notified()).await;
                continue;
            }

            if let Some(persisted) = Self::load_from_disk(data_dir, agent_id) {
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
    pub async fn send_message(
        self: &Arc<Self>,
        runner: Arc<dyn SubagentRunner>,
        agent_id: &str,
        message: String,
        wait: bool,
        data_dir: PathBuf,
    ) -> Value {
        let (prior_record, notify) = {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.contains_key(agent_id)
                && let Some(disk_rec) = Self::load_from_disk(&data_dir, agent_id)
            {
                guard.insert(
                    agent_id.to_string(),
                    LiveWorkerHandle {
                        record: disk_rec,
                        cancel_tx: None,
                        notify: Arc::new(Notify::new()),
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
            entry.record.status = SubagentState::Running;
            entry.record.last_prompt = message.clone();
            entry.record.updated_at_ms = Utc::now().timestamp_millis();
            entry.record.live_tool_calls = 0;
            entry.record.active_tool = None;
            entry.record.last_activity = Some("Continuing…".into());
            entry.cancel_tx = Some(cancel_tx);
            Self::persist(&data_dir, &entry.record);
            ((entry.record.clone(), cancel_rx), entry.notify.clone())
        };

        let (rec_snapshot, cancel_rx) = prior_record;
        let req = SubagentRequest {
            agent_id: rec_snapshot.agent_id.clone(),
            role: rec_snapshot.role.clone(),
            prompt: message,
            mode: rec_snapshot.mode.clone(),
            workspace_dir: PathBuf::from(&rec_snapshot.workspace),
            parent_conversation_id: rec_snapshot.parent_conversation_id.clone(),
            prior_history: rec_snapshot.history.clone(),
            reuse_workspace: true,
            existing_branch: rec_snapshot.branch.clone(),
            cancel_rx: Some(cancel_rx.clone()),
        };

        if wait {
            let start = Instant::now();
            let outcome = runner.run(req).await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let killed = *cancel_rx.borrow();
            let out = {
                let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.get_mut(&rec_snapshot.agent_id) {
                    entry.cancel_tx = None;
                    let v = Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                    Self::persist(&data_dir, &entry.record);
                    v
                } else {
                    json!({ "success": false, "agent_id": rec_snapshot.agent_id, "error": "Subagent disappeared" })
                }
            };
            notify.notify_waiters();
            out
        } else {
            let mgr = Arc::clone(self);
            let aid_bg = rec_snapshot.agent_id.clone();
            tokio::spawn(async move {
                let start = Instant::now();
                let outcome = runner.run(req).await;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                let killed = *cancel_rx.borrow();
                {
                    let mut guard = mgr.workers.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = guard.get_mut(&aid_bg) {
                        entry.cancel_tx = None;
                        let _ = Self::apply_run_outcome(&mut entry.record, outcome, elapsed_ms, killed);
                        Self::persist(&data_dir, &entry.record);
                    }
                }
                notify.notify_waiters();
            });
            json!({
                "success": true,
                "agent_id": rec_snapshot.agent_id,
                "role": rec_snapshot.role,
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

    /// Cancels a running subagent and optionally removes its isolated git worktree.
    pub fn kill(&self, agent_id: &str, remove_worktree: bool, data_dir: &Path) -> Value {
        let mut target_ws: Option<PathBuf> = None;
        let mut is_worktree = false;
        let mut found = false;
        let mut notify_opt: Option<Arc<Notify>> = None;

        {
            let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(agent_id) {
                found = true;
                if let Some(tx) = entry.cancel_tx.take() {
                    let _ = tx.send(true);
                }
                entry.record.status = SubagentState::Killed;
                entry.record.updated_at_ms = Utc::now().timestamp_millis();
                target_ws = Some(PathBuf::from(&entry.record.workspace));
                is_worktree = entry.record.mode == "worktree";
                Self::persist(data_dir, &entry.record);
                notify_opt = Some(entry.notify.clone());
            }
        }
        if let Some(n) = notify_opt {
            n.notify_waiters();
        }
        if !found {
            if let Some(mut rec) = Self::load_from_disk(data_dir, agent_id) {
                found = true;
                rec.status = SubagentState::Killed;
                rec.updated_at_ms = Utc::now().timestamp_millis();
                target_ws = Some(PathBuf::from(&rec.workspace));
                is_worktree = rec.mode == "worktree";
                Self::persist(data_dir, &rec);
            }
        }
        if !found {
            return json!({ "success": false, "error": format!("Unknown subagent '{agent_id}'.") });
        }

        let mut worktree_removed = false;
        if remove_worktree
            && is_worktree
            && let Some(wt) = target_ws
            && wt.exists()
            && let Ok(repo_top) = crate::git::top_level(&wt)
        {
            worktree_removed = crate::git::remove_worktree(&repo_top, &wt, true).is_ok();
        }

        json!({
            "success": true,
            "agent_id": agent_id,
            "status": "killed",
            "worktree_removed": worktree_removed,
        })
    }
}

async fn confirm_worktree_if_needed(
    ctx: &ToolContext,
    mode: &str,
    role: &str,
    prompt: &str,
) -> bool {
    if !matches!(mode, "worktree" | "shell") || ctx.unattended || ctx.settings.is_full_access_mode() {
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
                ("Workspace".into(), ctx.workspace_dir.display().to_string()),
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
        Self { runner, manager: None }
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
            description: "Run a focused child subagent synchronously and return its result (plus a persistent `agent_id` you can later follow up on with `subagent_message`). Use `mode: 'readonly'` (default — read-only files + read-only PowerShell when Full Access is active), `mode: 'shell'` (workspace + PowerShell commands/tests), or `mode: 'worktree'` (isolated git-worktree edits + PowerShell). For non-blocking parallel background workers, use `subagent_spawn`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Short role title (e.g. 'Codebase Explorer', 'Diff Reviewer', 'Test Writer')" },
                    "prompt": { "type": "string", "description": "Self-contained task instructions and what structured summary to return" },
                    "mode": { "type": "string", "enum": ["readonly", "shell", "worktree"], "description": "Isolation mode: 'readonly' (default, read-only files + PowerShell when Full Access is active), 'shell' (PowerShell + workspace), or 'worktree' (isolated git worktree + PowerShell)" }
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
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "readonly" | "shell" | "worktree"))
                .unwrap_or_else(|| "readonly".to_string());

            if !confirm_worktree_if_needed(ctx, &mode, &role, &prompt).await {
                return json!({ "success": false, "error": "User declined worktree subagent." });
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
                ctx.workspace_dir.clone(),
                ctx.conversation_id.clone(),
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
        Self { runner, manager: None }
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
            description: "Spawn an asynchronous background subagent immediately without blocking. Returns an `agent_id` in milliseconds so you can fan out multiple parallel workers ('readonly' researchers with PowerShell when Full Access is on, 'shell' workers with PowerShell, or isolated git-'worktree' implementers with PowerShell), keep working, and later inspect with `subagent_status` or follow up via `subagent_message`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Distinct 2-5 word role title (e.g. 'Auth Auditor', 'Frontend Worker')" },
                    "prompt": { "type": "string", "description": "Clear self-contained task and what to return" },
                    "mode": { "type": "string", "enum": ["readonly", "shell", "worktree"], "description": "'readonly' (default, read-only files + PowerShell when Full Access is active), 'shell' (PowerShell + workspace), or 'worktree' (isolated git worktree + PowerShell)" }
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
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "readonly" | "shell" | "worktree"))
                .unwrap_or_else(|| "readonly".to_string());

            if !confirm_worktree_if_needed(ctx, &mode, &role, &prompt).await {
                return json!({ "success": false, "error": "User declined worktree subagent." });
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
                ctx.workspace_dir.clone(),
                ctx.conversation_id.clone(),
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
        Self { manager: Some(manager) }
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
            description: "Check the live or persisted status and result of a spawned subagent (`agent_id`). Optionally pass `wait_seconds` (0..60, default 15 when omitted) to wait until it finishes without spin-polling.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string", "description": "Subagent ID returned by subagent or subagent_spawn" },
                    "wait_seconds": { "type": "integer", "description": "Optional seconds to wait for completion (0..60, default 15)" }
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
            description: "Send a follow-up message to an existing subagent (`agent_id`), preserving its full multi-turn conversation history and isolated worktree (even across restarts). Set `wait: true` (default) to return the reply directly, or `wait: false` to run asynchronously.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string", "description": "Existing subagent ID to continue" },
                    "message": { "type": "string", "description": "Follow-up task, clarification, or review feedback" },
                    "wait": { "type": "boolean", "description": "Wait for the follow-up turn to finish (default true)" }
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
            let wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(true);
            let mgr = self
                .manager
                .clone()
                .unwrap_or_else(|| Arc::clone(SubagentManager::global()));
            mgr.send_message(runner, agent_id, message, wait, ctx.data_dir.clone())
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
        Self { manager: Some(manager) }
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
            description: "Cancel a running subagent immediately and optionally delete its isolated git worktree (`remove_worktree: true`).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string", "description": "Subagent ID to terminate" },
                    "remove_worktree": { "type": "boolean", "description": "Remove the worker's git worktree folder after killing (default false)" }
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
        }
    }

    #[tokio::test]
    async fn subagent_tool_dispatches_readonly_and_worktree() {
        let dir = std::env::temp_dir().join(format!("gestu-sub-sync-{}", uuid::Uuid::new_v4().simple()));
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
        assert!(out.get("_history").is_none(), "internal history must not leak to tool JSON");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn async_parallel_subagents_multi_turn_resume_and_kill() {
        let dir = std::env::temp_dir().join(format!("gestu-sub-async-{}", uuid::Uuid::new_v4().simple()));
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
        assert!(t0.elapsed() < Duration::from_millis(50), "spawn must be non-blocking");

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
            .execute(json!({ "role": "Long Worker", "prompt": "Wait forever" }), &ctx)
            .await;
        let cid = c["agent_id"].as_str().unwrap();
        mgr.report_progress(cid, 3, Some("memory_recall".into()), Some("Checking memories".into()));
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
}
