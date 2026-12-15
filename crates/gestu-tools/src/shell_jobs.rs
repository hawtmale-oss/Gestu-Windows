//! Background process management (`bg_start`, `bg_output`, `bg_stop`, `bg_list`) and live
//! coding task-checklist tracking (`todo_write`) backed by [`crate::harness`].
//!
//! Exposes `BackgroundJobRegistry` and `HarnessGoalState` directly to the LLM so coding agents
//! can launch dev servers / watchers without blocking turns, poll live stdout/stderr, stop
//! servers cleanly, and track multi-step progress without interrupting the user with a modal.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};

use crate::gates::DestructiveActionType;
use crate::harness::{BackgroundJobRegistry, HarnessGoalState, HarnessTodoItem, TodoStatus};
use crate::powershell::resolve_shell_cwd;
use crate::registry::{Tool, ToolContext, ToolEffect};

static SHARED_BG_JOBS: OnceLock<Arc<BackgroundJobRegistry>> = OnceLock::new();
static SHARED_TODOS: OnceLock<Mutex<HashMap<String, HarnessGoalState>>> = OnceLock::new();

pub fn shared_bg_jobs() -> Arc<BackgroundJobRegistry> {
    SHARED_BG_JOBS
        .get_or_init(|| Arc::new(BackgroundJobRegistry::new()))
        .clone()
}

fn shared_todos() -> &'static Mutex<HashMap<String, HarnessGoalState>> {
    SHARED_TODOS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns the current structured todo checklist for `conversation_id` (used by UI / tests).
pub fn current_todo_state(conversation_id: &str) -> Option<HarnessGoalState> {
    shared_todos()
        .lock()
        .ok()
        .and_then(|m| m.get(conversation_id).cloned())
}

// --- 1. bg_start -------------------------------------------------------------

pub struct BgStartTool {
    jobs: Arc<BackgroundJobRegistry>,
}

impl BgStartTool {
    pub fn new(jobs: Arc<BackgroundJobRegistry>) -> Self {
        Self { jobs }
    }
}

impl Tool for BgStartTool {
    fn id(&self) -> &'static str {
        "bg_start"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Start a long-running background PowerShell process (e.g., dev server, file watcher, test runner) in the workspace and return its `job_id` immediately. Attached to Gestu's Job Object so zero orphan processes leak on exit. Use `bg_output` to read live logs and `bg_stop` to terminate it.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "PowerShell command to run in the background" },
                    "cwd": { "type": "string", "description": "Optional workspace subdirectory" }
                },
                "required": ["command"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(command) = args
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
            if !ctx.unattended
                && let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::ShellCommand,
                        "Start background process",
                        command.chars().take(120).collect::<String>(),
                        vec![
                            ("Command".into(), command.to_string()),
                            ("Workspace".into(), run_cwd.display().to_string()),
                        ],
                        "",
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined bg_start." });
            }
            let utf8_cmd = format!(
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8;\n{command}"
            );
            match self
                .jobs
                .start(&utf8_cmd, &run_cwd, ctx.attach_child_pid.as_ref())
            {
                Ok(summary) => json!({
                    "success": true,
                    "job_id": summary.id,
                    "pid": summary.pid,
                    "running": summary.running,
                    "workspace": run_cwd.display().to_string(),
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 2. bg_output ------------------------------------------------------------

pub struct BgOutputTool {
    jobs: Arc<BackgroundJobRegistry>,
}

impl BgOutputTool {
    pub fn new(jobs: Arc<BackgroundJobRegistry>) -> Self {
        Self { jobs }
    }
}

impl Tool for BgOutputTool {
    fn id(&self) -> &'static str {
        "bg_output"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read the latest stdout/stderr lines and running/exit status of a background process started with `bg_start`. Optionally wait `wait_ms` (0..10000ms) first for startup output.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "job_id": { "type": "string", "description": "Job ID returned by bg_start" },
                    "tail_lines": { "type": "integer", "description": "Number of recent lines per stream (1..400, default 120)" },
                    "wait_ms": { "type": "integer", "description": "Optional milliseconds to wait before reading (0..10000)" }
                },
                "required": ["job_id"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(job_id) = args
                .get("job_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "job_id is required" });
            };
            let tail_lines = args
                .get("tail_lines")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(1, 400))
                .unwrap_or(120);
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            match self.jobs.output(job_id) {
                Ok(out) => {
                    let stdout_tail = if out.stdout.len() > tail_lines {
                        &out.stdout[out.stdout.len() - tail_lines..]
                    } else {
                        &out.stdout[..]
                    };
                    let stderr_tail = if out.stderr.len() > tail_lines {
                        &out.stderr[out.stderr.len() - tail_lines..]
                    } else {
                        &out.stderr[..]
                    };
                    json!({
                        "success": true,
                        "job_id": out.id,
                        "running": out.running,
                        "exit_code": out.exit_code,
                        "stdout": stdout_tail.join("\n"),
                        "stderr": stderr_tail.join("\n"),
                    })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 3. bg_stop --------------------------------------------------------------

pub struct BgStopTool {
    jobs: Arc<BackgroundJobRegistry>,
}

impl BgStopTool {
    pub fn new(jobs: Arc<BackgroundJobRegistry>) -> Self {
        Self { jobs }
    }
}

impl Tool for BgStopTool {
    fn id(&self) -> &'static str {
        "bg_stop"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Stop and clean up a running background process started with `bg_start`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "job_id": { "type": "string", "description": "Job ID to terminate" }
                },
                "required": ["job_id"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(job_id) = args
                .get("job_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "job_id is required" });
            };
            match self.jobs.kill(job_id) {
                Ok(was_running) => json!({
                    "success": true,
                    "job_id": job_id,
                    "stopped": true,
                    "was_running": was_running
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 4. bg_list --------------------------------------------------------------

pub struct BgListTool {
    jobs: Arc<BackgroundJobRegistry>,
}

impl BgListTool {
    pub fn new(jobs: Arc<BackgroundJobRegistry>) -> Self {
        Self { jobs }
    }
}

impl Tool for BgListTool {
    fn id(&self) -> &'static str {
        "bg_list"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List all active and finished background jobs managed by Gestu.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(&'a self, _args: Value, _ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let list = self.jobs.list();
            json!({
                "success": true,
                "count": list.len(),
                "jobs": list,
            })
        })
    }
}

// --- 5. todo_write -----------------------------------------------------------

pub struct TodoWriteTool;

fn parse_todo_status(raw: &str) -> TodoStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "in_progress" | "in-progress" | "active" | "working" => TodoStatus::InProgress,
        "completed" | "done" | "finished" => TodoStatus::Completed,
        "blocked" | "failed" | "error" => TodoStatus::Blocked,
        _ => TodoStatus::Pending,
    }
}

impl Tool for TodoWriteTool {
    fn id(&self) -> &'static str {
        "todo_write"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create or update your structured multi-step engineering checklist for the active session (non-blocking progress tracker, equivalent to Claude Code TodoWrite / Codex update_plan). Pass the full ordered `items` array with `id`, `title`, and `status` ('pending', 'in_progress', 'completed', 'blocked').".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "goal": { "type": "string", "description": "Short high-level goal summary" },
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "title": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "blocked"] },
                                "notes": { "type": "string" }
                            },
                            "required": ["id", "title", "status"]
                        }
                    }
                },
                "required": ["items"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(arr) = args.get("items").and_then(|v| v.as_array()) else {
                return json!({ "success": false, "error": "'items' array is required." });
            };
            let key = ctx
                .conversation_id
                .clone()
                .unwrap_or_else(|| "default".to_string());
            let mut map = shared_todos().lock().unwrap_or_else(|e| e.into_inner());
            let entry = map
                .entry(key.clone())
                .or_insert_with(|| HarnessGoalState::new(""));
            if let Some(goal) = args.get("goal").and_then(|v| v.as_str()) {
                entry.set_goal(goal);
            }
            entry.items.clear();
            for (idx, item) in arr.iter().enumerate() {
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("step-{}", idx + 1));
                let title = item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if title.is_empty() {
                    continue;
                }
                let status = item
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(parse_todo_status)
                    .unwrap_or(TodoStatus::Pending);
                let notes = item
                    .get("notes")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                entry.upsert_item(HarnessTodoItem {
                    id,
                    title,
                    status,
                    notes,
                });
            }
            let (done, total) = entry.progress();
            let markdown = entry.render_markdown();
            json!({
                "success": true,
                "completed": done,
                "total": total,
                "markdown": markdown,
            })
        })
    }
}

pub fn shell_job_tools() -> Vec<Arc<dyn Tool>> {
    let jobs = shared_bg_jobs();
    vec![
        Arc::new(BgStartTool::new(jobs.clone())),
        Arc::new(BgOutputTool::new(jobs.clone())),
        Arc::new(BgStopTool::new(jobs.clone())),
        Arc::new(BgListTool::new(jobs)),
        Arc::new(TodoWriteTool),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::AppSettings;
    use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};

    fn make_ctx(ws: std::path::PathBuf) -> ToolContext {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some(format!("conv-{}", uuid::Uuid::new_v4())),
            unattended: false,
            pinned_notes: Arc::new(Mutex::new(String::new())),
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
    async fn bg_tools_start_poll_list_and_stop_cleanly() {
        let ws = std::env::temp_dir().join(format!("gestu-bg-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_ctx(ws.clone());
        let jobs = Arc::new(BackgroundJobRegistry::new());
        let started = BgStartTool::new(jobs.clone())
            .execute(
                json!({ "command": "Write-Output 'SERVER_READY_8899'; Start-Sleep -Seconds 30" }),
                &ctx,
            )
            .await;
        assert_eq!(started["success"], true);
        let jid = started["job_id"].as_str().unwrap().to_string();

        let out = BgOutputTool::new(jobs.clone())
            .execute(json!({ "job_id": jid, "wait_ms": 800 }), &ctx)
            .await;
        assert_eq!(out["success"], true);
        assert!(
            out["stdout"].as_str().unwrap().contains("SERVER_READY_8899"),
            "expected startup marker, got: {out}"
        );

        let list = BgListTool::new(jobs.clone()).execute(json!({}), &ctx).await;
        assert_eq!(list["count"], 1);

        let stopped = BgStopTool::new(jobs.clone())
            .execute(json!({ "job_id": jid }), &ctx)
            .await;
        assert_eq!(stopped["stopped"], true);
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn todo_write_updates_structured_progress() {
        let ctx = make_ctx(std::env::temp_dir());
        let res = TodoWriteTool
            .execute(
                json!({
                    "goal": "Ship feature",
                    "items": [
                        { "id": "1", "title": "Inspect code", "status": "completed" },
                        { "id": "2", "title": "Implement patch", "status": "in_progress" },
                        { "id": "3", "title": "Verify tests", "status": "pending" }
                    ]
                }),
                &ctx,
            )
            .await;
        assert_eq!(res["success"], true);
        assert_eq!(res["completed"], 1);
        assert_eq!(res["total"], 3);
        let saved = current_todo_state(ctx.conversation_id.as_deref().unwrap()).unwrap();
        assert_eq!(saved.progress(), (1, 3));
    }
}
