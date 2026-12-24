//! Controlled Depth-1 Peer-to-Peer Messaging (`team_send_message` / alias `send_message`,
//! `team_inbox`) and Shared Team Task Board (`team_task_create`, `team_task_list`,
//! `team_task_claim`, `team_task_update`).
//!
//! Safety invariants:
//! - Workers remain strictly at depth 1 (cannot spawn nested subagents).
//! - Sibling identity and team boundaries are derived from `ctx.conversation_id` +
//!   `SubagentManager::parent_conversation_id_for`, so workers can only message or claim tasks
//!   within their own parent conversation's team.
//! - Rate-limited to 12 messages per `(from_id, to_id)` pair per team session (8 KiB max).
//! - Persisted atomically (`.tmp` + rename) under `<data_dir>/teams/<sanitized_team_id>.json`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use chrono::Utc;
use gestu_llm::stream::ToolSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::registry::{Tool, ToolContext, ToolEffect};
use crate::subagent::SubagentManager;

const MAX_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_MESSAGES_PER_PAIR: usize = 12;
const MAX_STORED_MESSAGES: usize = 120;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TeamTaskStatus {
    Pending,
    InProgress,
    Completed,
    Blocked,
}

impl TeamTaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Blocked => "blocked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" => Ok(Self::Pending),
            "in_progress" | "inprogress" | "running" => Ok(Self::InProgress),
            "completed" | "done" => Ok(Self::Completed),
            "blocked" => Ok(Self::Blocked),
            other => Err(format!(
                "Invalid task status '{other}'. Expected: pending, in_progress, completed, blocked."
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMessage {
    pub id: String,
    pub from_id: String,
    pub from_role: String,
    pub to_id: String,
    pub content: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub read_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamTask {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub status: TeamTaskStatus,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub write_scopes: Vec<String>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub result_summary: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedTeam {
    team_id: String,
    #[serde(default)]
    messages: Vec<TeamMessage>,
    #[serde(default)]
    tasks: Vec<TeamTask>,
    #[serde(default)]
    next_task_num: u64,
}

pub struct TeamCaller {
    pub team_id: String,
    pub caller_id: String,
    pub caller_role: String,
    pub is_parent: bool,
}

pub struct TeamHub {
    teams: Mutex<HashMap<String, PersistedTeam>>,
}

static GLOBAL_TEAM_HUB: OnceLock<Arc<TeamHub>> = OnceLock::new();

impl Default for TeamHub {
    fn default() -> Self {
        Self::new()
    }
}

impl TeamHub {
    pub fn new() -> Self {
        Self {
            teams: Mutex::new(HashMap::new()),
        }
    }

    pub fn global() -> &'static Arc<TeamHub> {
        GLOBAL_TEAM_HUB.get_or_init(|| Arc::new(Self::new()))
    }

    pub fn resolve_caller(ctx: &ToolContext, mgr: &SubagentManager) -> TeamCaller {
        let conv = ctx.conversation_id.as_deref().unwrap_or("").trim();
        let child_id = conv
            .strip_prefix("subagent-")
            .or_else(|| conv.strip_prefix("cli-sub-"));
        if let Some(agent_id) = child_id {
            let parent = mgr
                .parent_conversation_id_for(agent_id)
                .unwrap_or_else(|| "default".to_string());
            let role = mgr
                .role_for(agent_id)
                .unwrap_or_else(|| "Subagent".to_string());
            TeamCaller {
                team_id: parent,
                caller_id: agent_id.to_string(),
                caller_role: role,
                is_parent: false,
            }
        } else {
            TeamCaller {
                team_id: if conv.is_empty() {
                    "default".to_string()
                } else {
                    conv.to_string()
                },
                caller_id: "parent".to_string(),
                caller_role: "Lead".to_string(),
                is_parent: true,
            }
        }
    }

    fn team_path(data_dir: &Path, team_id: &str) -> PathBuf {
        let safe: String = team_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(80)
            .collect();
        let name = if safe.is_empty() { "default" } else { &safe };
        data_dir.join("teams").join(format!("{name}.json"))
    }

    fn load_into_cache<'a>(
        guard: &'a mut HashMap<String, PersistedTeam>,
        data_dir: &Path,
        team_id: &str,
    ) -> &'a mut PersistedTeam {
        if !guard.contains_key(team_id) {
            let path = Self::team_path(data_dir, team_id);
            let loaded = std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str::<PersistedTeam>(&s).ok())
                .unwrap_or_else(|| PersistedTeam {
                    team_id: team_id.to_string(),
                    ..Default::default()
                });
            guard.insert(team_id.to_string(), loaded);
        }
        guard.get_mut(team_id).expect("team just inserted")
    }

    fn persist_atomic(data_dir: &Path, team: &PersistedTeam) {
        let path = Self::team_path(data_dir, &team.team_id);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(team) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    /// Sends a peer message within the caller's team, delivering live to running recipients via
    /// `SubagentManager::deliver_live_peer_message` (backed by `TurnOptions.steering_rx`).
    pub fn send_message(
        &self,
        caller: &TeamCaller,
        to_raw: &str,
        content: &str,
        data_dir: &Path,
        mgr: &SubagentManager,
    ) -> Result<Value, String> {
        let to = to_raw.trim();
        if to.is_empty() {
            return Err("'to' is required.".into());
        }
        let body = content.trim();
        if body.is_empty() {
            return Err("'message' is required.".into());
        }
        if body.len() > MAX_MESSAGE_BYTES {
            return Err(format!(
                "Peer message exceeds maximum size ({MAX_MESSAGE_BYTES} bytes)."
            ));
        }

        let target_norm = match to.to_ascii_lowercase().as_str() {
            "parent" | "lead" | "coordinator" | "main" => "parent".to_string(),
            "all" | "broadcast" | "*" => "all".to_string(),
            _ => to.to_string(),
        };

        let peers = mgr.team_peers_for(&caller.team_id);
        if target_norm != "parent" && target_norm != "all" {
            let belongs = peers.iter().any(|p| p.agent_id == target_norm);
            if !belongs {
                return Err(format!(
                    "Recipient '{to}' is not a member of this team (cross-team messaging is blocked)."
                ));
            }
        }

        let now = Utc::now().timestamp_millis();
        let msg_id = format!("msg-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let live_targets: Vec<String> = if target_norm == "all" {
            peers
                .iter()
                .filter(|p| p.agent_id != caller.caller_id)
                .map(|p| p.agent_id.clone())
                .collect()
        } else if target_norm == "parent" {
            Vec::new()
        } else {
            vec![target_norm.clone()]
        };

        {
            let mut guard = self.teams.lock().unwrap_or_else(|e| e.into_inner());
            let team = Self::load_into_cache(&mut guard, data_dir, &caller.team_id);
            let pair_count = team
                .messages
                .iter()
                .filter(|m| m.from_id == caller.caller_id && m.to_id == target_norm)
                .count();
            if pair_count >= MAX_MESSAGES_PER_PAIR {
                return Err(format!(
                    "Rate limit reached: max {MAX_MESSAGES_PER_PAIR} messages from '{}' to '{}' in this team session.",
                    caller.caller_id, target_norm
                ));
            }
            team.messages.push(TeamMessage {
                id: msg_id.clone(),
                from_id: caller.caller_id.clone(),
                from_role: caller.caller_role.clone(),
                to_id: target_norm.clone(),
                content: body.to_string(),
                created_at_ms: now,
                read_by: vec![caller.caller_id.clone()],
            });
            if team.messages.len() > MAX_STORED_MESSAGES {
                let drop_n = team.messages.len() - MAX_STORED_MESSAGES;
                team.messages.drain(..drop_n);
            }
            Self::persist_atomic(data_dir, team);
        }

        let formatted = format!(
            "[Peer message from {} ({})]:\n{body}",
            caller.caller_role, caller.caller_id
        );
        let mut live_delivered = Vec::new();
        let mut buffered = Vec::new();
        for tid in &live_targets {
            if mgr.deliver_live_peer_message(tid, formatted.clone()) {
                live_delivered.push(tid.clone());
            } else {
                buffered.push(tid.clone());
            }
        }
        Ok(json!({
            "success": true,
            "message_id": msg_id,
            "from": caller.caller_id,
            "to": target_norm,
            "live_delivered": live_delivered,
            "buffered": buffered,
        }))
    }

    /// Reads unread messages addressed to `caller` (or `"all"`), marking them read unless
    /// `include_read` is used only for inspection.
    pub fn drain_inbox(
        &self,
        team_id: &str,
        recipient_id: &str,
        mark_read: bool,
        include_read: bool,
        data_dir: &Path,
    ) -> Vec<TeamMessage> {
        let mut guard = self.teams.lock().unwrap_or_else(|e| e.into_inner());
        let team = Self::load_into_cache(&mut guard, data_dir, team_id);
        let mut out = Vec::new();
        let mut mutated = false;
        for msg in &mut team.messages {
            let matches = msg.to_id == recipient_id
                || (msg.to_id == "all" && msg.from_id != recipient_id);
            if !matches {
                continue;
            }
            let already_read = msg.read_by.iter().any(|r| r == recipient_id);
            if !already_read || include_read {
                out.push(msg.clone());
                if mark_read && !already_read {
                    msg.read_by.push(recipient_id.to_string());
                    mutated = true;
                }
            }
        }
        if mutated {
            Self::persist_atomic(data_dir, team);
        }
        out
    }

    pub fn create_task(
        &self,
        team_id: &str,
        title: String,
        description: String,
        blocked_by: Vec<String>,
        write_scopes: Vec<String>,
        data_dir: &Path,
    ) -> Result<TeamTask, String> {
        let t = title.trim();
        if t.is_empty() {
            return Err("'title' is required.".into());
        }
        let mut guard = self.teams.lock().unwrap_or_else(|e| e.into_inner());
        let team = Self::load_into_cache(&mut guard, data_dir, team_id);
        for dep in &blocked_by {
            if !team.tasks.iter().any(|existing| existing.id == *dep) {
                return Err(format!("Unknown dependency task '{dep}' in blocked_by."));
            }
        }
        team.next_task_num += 1;
        let id = format!("task-{}", team.next_task_num);
        if would_create_cycle(&team.tasks, &id, &blocked_by) {
            team.next_task_num -= 1;
            return Err("Dependency cycle detected in blocked_by.".into());
        }
        let now = Utc::now().timestamp_millis();
        let initial_status = if blocked_by.iter().all(|dep| {
            team.tasks
                .iter()
                .any(|x| x.id == *dep && x.status == TeamTaskStatus::Completed)
        }) {
            TeamTaskStatus::Pending
        } else {
            TeamTaskStatus::Blocked
        };
        let task = TeamTask {
            id,
            title: t.to_string(),
            description: description.trim().to_string(),
            status: initial_status,
            owner: None,
            blocked_by,
            write_scopes: normalize_scopes(write_scopes),
            revision: 1,
            result_summary: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        team.tasks.push(task.clone());
        Self::persist_atomic(data_dir, team);
        Ok(task)
    }

    pub fn list_tasks(&self, team_id: &str, data_dir: &Path) -> Vec<TeamTask> {
        let mut guard = self.teams.lock().unwrap_or_else(|e| e.into_inner());
        let team = Self::load_into_cache(&mut guard, data_dir, team_id);
        team.tasks.clone()
    }

    pub fn claim_task(
        &self,
        caller: &TeamCaller,
        task_id: &str,
        data_dir: &Path,
    ) -> Result<(TeamTask, Vec<String>), String> {
        let mut guard = self.teams.lock().unwrap_or_else(|e| e.into_inner());
        let team = Self::load_into_cache(&mut guard, data_dir, &caller.team_id);

        let completed: HashSet<String> = team
            .tasks
            .iter()
            .filter(|t| t.status == TeamTaskStatus::Completed)
            .map(|t| t.id.clone())
            .collect();

        let Some(idx) = team.tasks.iter().position(|t| t.id == task_id) else {
            return Err(format!("Unknown team task '{task_id}'."));
        };
        let task_snapshot = team.tasks[idx].clone();
        if let Some(ref owner) = task_snapshot.owner {
            return Err(format!("Task '{task_id}' is already owned by '{owner}'."));
        }
        if !matches!(
            task_snapshot.status,
            TeamTaskStatus::Pending | TeamTaskStatus::Blocked
        ) {
            return Err(format!(
                "Task '{task_id}' is not claimable (status: {}).",
                task_snapshot.status.as_str()
            ));
        }
        let unmet: Vec<String> = task_snapshot
            .blocked_by
            .iter()
            .filter(|d| !completed.contains(*d))
            .cloned()
            .collect();
        if !unmet.is_empty() {
            return Err(format!(
                "Task '{task_id}' is still blocked by: {}.",
                unmet.join(", ")
            ));
        }

        let mut scope_warnings = Vec::new();
        for other in &team.tasks {
            if other.id == task_id || other.status != TeamTaskStatus::InProgress {
                continue;
            }
            for s1 in &task_snapshot.write_scopes {
                for s2 in &other.write_scopes {
                    if scopes_overlap(s1, s2) {
                        scope_warnings.push(format!(
                            "Scope '{s1}' overlaps with active task '{}' ({}) owned by '{}'.",
                            other.id,
                            s2,
                            other.owner.as_deref().unwrap_or("unassigned")
                        ));
                    }
                }
            }
        }

        let t = &mut team.tasks[idx];
        t.owner = Some(caller.caller_id.clone());
        t.status = TeamTaskStatus::InProgress;
        t.revision = t.revision.saturating_add(1);
        t.updated_at_ms = Utc::now().timestamp_millis();
        let updated = t.clone();
        Self::persist_atomic(data_dir, team);
        Ok((updated, scope_warnings))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_task(
        &self,
        team_id: &str,
        task_id: &str,
        status: Option<TeamTaskStatus>,
        result_summary: Option<String>,
        write_scopes: Option<Vec<String>>,
        expected_revision: Option<u64>,
        data_dir: &Path,
    ) -> Result<(TeamTask, Vec<String>), String> {
        let mut guard = self.teams.lock().unwrap_or_else(|e| e.into_inner());
        let team = Self::load_into_cache(&mut guard, data_dir, team_id);
        let Some(idx) = team.tasks.iter().position(|t| t.id == task_id) else {
            return Err(format!("Unknown team task '{task_id}'."));
        };
        if let Some(exp) = expected_revision
            && team.tasks[idx].revision != exp
        {
            return Err(format!(
                "Revision conflict on '{task_id}': expected {exp}, current {}. Re-list tasks and retry.",
                team.tasks[idx].revision
            ));
        }
        let now = Utc::now().timestamp_millis();
        {
            let t = &mut team.tasks[idx];
            if let Some(st) = status {
                t.status = st;
            }
            if let Some(sum) = result_summary {
                t.result_summary = Some(sum);
            }
            if let Some(scopes) = write_scopes {
                t.write_scopes = normalize_scopes(scopes);
            }
            t.revision = t.revision.saturating_add(1);
            t.updated_at_ms = now;
        }
        let updated = team.tasks[idx].clone();

        // Auto-unblock downstream tasks whose blockers are now all completed.
        let completed: HashSet<String> = team
            .tasks
            .iter()
            .filter(|t| t.status == TeamTaskStatus::Completed)
            .map(|t| t.id.clone())
            .collect();
        let mut unblocked = Vec::new();
        for t in &mut team.tasks {
            if t.status == TeamTaskStatus::Blocked
                && t.blocked_by.iter().all(|d| completed.contains(d))
            {
                t.status = TeamTaskStatus::Pending;
                t.revision = t.revision.saturating_add(1);
                t.updated_at_ms = now;
                unblocked.push(t.id.clone());
            }
        }
        Self::persist_atomic(data_dir, team);
        Ok((updated, unblocked))
    }

    pub fn format_team_coordination_block(
        &self,
        team_id: &str,
        self_id: &str,
        mgr: &SubagentManager,
    ) -> String {
        let peers = mgr.team_peers_for(team_id);
        let mut lines = vec![
            "## Team Coordination (Depth-1 Sibling Collaboration)".to_string(),
            format!("- Your worker ID: `{self_id}` (team `{team_id}`)"),
            "- You can message siblings directly with `team_send_message` (alias `send_message`) and coordinate via `team_inbox`, `team_task_list`, `team_task_claim`, `team_task_update`, `team_task_create`.".to_string(),
            "- You CANNOT spawn nested subagents.".to_string(),
        ];
        let others: Vec<_> = peers.into_iter().filter(|p| p.agent_id != self_id).collect();
        if !others.is_empty() {
            lines.push("- Sibling workers in this team:".to_string());
            for p in others.iter().take(12) {
                lines.push(format!("  - `{}` — {} ({})", p.agent_id, p.role, p.status));
            }
        }
        lines.join("\n")
    }
}

fn normalize_scopes(scopes: Vec<String>) -> Vec<String> {
    scopes
        .into_iter()
        .map(|s| s.trim().replace('\\', "/"))
        .filter(|s| !s.is_empty())
        .collect()
}

fn scopes_overlap(a: &str, b: &str) -> bool {
    let al = a.trim_end_matches("/**").trim_end_matches('/').to_ascii_lowercase();
    let bl = b.trim_end_matches("/**").trim_end_matches('/').to_ascii_lowercase();
    if al.is_empty() || bl.is_empty() {
        return false;
    }
    al == bl || al.starts_with(&format!("{bl}/")) || bl.starts_with(&format!("{al}/"))
}

fn would_create_cycle(existing: &[TeamTask], new_id: &str, blocked_by: &[String]) -> bool {
    fn dfs(existing: &[TeamTask], cur: &str, target: &str, seen: &mut HashSet<String>) -> bool {
        if cur == target {
            return true;
        }
        if !seen.insert(cur.to_string()) {
            return false;
        }
        if let Some(task) = existing.iter().find(|t| t.id == cur) {
            for dep in &task.blocked_by {
                if dfs(existing, dep, target, seen) {
                    return true;
                }
            }
        }
        false
    }
    let mut seen = HashSet::new();
    blocked_by
        .iter()
        .any(|dep| dfs(existing, dep, new_id, &mut seen))
}

// --- Built-in Team Tools -----------------------------------------------------

pub fn team_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(TeamSendMessageTool),
        Arc::new(TeamInboxTool),
        Arc::new(TeamTaskCreateTool),
        Arc::new(TeamTaskListTool),
        Arc::new(TeamTaskClaimTool),
        Arc::new(TeamTaskUpdateTool),
    ]
}

struct TeamSendMessageTool;
impl Tool for TeamSendMessageTool {
    fn id(&self) -> &'static str {
        "team_send_message"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Send a peer message to a sibling subagent (`agent_id`), `'all'`, or `'parent'` within the same team. Live running siblings receive it at the top of their next loop iteration.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "Sibling agent_id, 'all', or 'parent'" },
                    "message": { "type": "string", "description": "Message body (max 8 KiB)" }
                },
                "required": ["to", "message"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("");
            let msg = args
                .get("message")
                .or_else(|| args.get("content"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let mgr = SubagentManager::global();
            let caller = TeamHub::resolve_caller(ctx, mgr);
            match TeamHub::global().send_message(&caller, to, msg, &ctx.data_dir, mgr) {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

struct TeamInboxTool;
impl Tool for TeamInboxTool {
    fn id(&self) -> &'static str {
        "team_inbox"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read peer messages addressed to you (or 'all') in the current team."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "include_read": { "type": "boolean", "description": "Include previously read messages (default false)" },
                    "mark_read": { "type": "boolean", "description": "Mark returned messages as read (default true)" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let include_read = args
                .get("include_read")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mark_read = args
                .get("mark_read")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let mgr = SubagentManager::global();
            let caller = TeamHub::resolve_caller(ctx, mgr);
            let msgs = TeamHub::global().drain_inbox(
                &caller.team_id,
                &caller.caller_id,
                mark_read,
                include_read,
                &ctx.data_dir,
            );
            json!({
                "success": true,
                "team_id": caller.team_id,
                "self_id": caller.caller_id,
                "count": msgs.len(),
                "messages": msgs,
            })
        })
    }
}

struct TeamTaskCreateTool;
impl Tool for TeamTaskCreateTool {
    fn id(&self) -> &'static str {
        "team_task_create"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create a shared task on the team task board with optional dependencies (`blocked_by`) and `write_scopes`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "blocked_by": { "type": "array", "items": { "type": "string" } },
                    "write_scopes": { "type": "array", "items": { "type": "string" }, "description": "Paths/dirs this task plans to modify" }
                },
                "required": ["title"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let desc = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let blocked_by: Vec<String> = args
                .get("blocked_by")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let write_scopes: Vec<String> = args
                .get("write_scopes")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let caller = TeamHub::resolve_caller(ctx, SubagentManager::global());
            match TeamHub::global().create_task(
                &caller.team_id,
                title.to_string(),
                desc.to_string(),
                blocked_by,
                write_scopes,
                &ctx.data_dir,
            ) {
                Ok(task) => json!({ "success": true, "task": task }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

struct TeamTaskListTool;
impl Tool for TeamTaskListTool {
    fn id(&self) -> &'static str {
        "team_task_list"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List all tasks on the shared team task board, including owners, revisions, blockers, and write scopes.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let caller = TeamHub::resolve_caller(ctx, SubagentManager::global());
            let tasks = TeamHub::global().list_tasks(&caller.team_id, &ctx.data_dir);
            json!({
                "success": true,
                "team_id": caller.team_id,
                "count": tasks.len(),
                "tasks": tasks,
            })
        })
    }
}

struct TeamTaskClaimTool;
impl Tool for TeamTaskClaimTool {
    fn id(&self) -> &'static str {
        "team_task_claim"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Atomically claim an unowned, unblocked task on the shared team board. Returns write-scope overlap warnings if another active task touches the same paths.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" }
                },
                "required": ["task_id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let task_id = args.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
            let caller = TeamHub::resolve_caller(ctx, SubagentManager::global());
            match TeamHub::global().claim_task(&caller, task_id, &ctx.data_dir) {
                Ok((task, warnings)) => json!({
                    "success": true,
                    "task": task,
                    "scope_warnings": warnings,
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

struct TeamTaskUpdateTool;
impl Tool for TeamTaskUpdateTool {
    fn id(&self) -> &'static str {
        "team_task_update"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Update a task's status, result_summary, or write_scopes with optional optimistic `expected_revision` CAS check.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "blocked"] },
                    "result_summary": { "type": "string" },
                    "write_scopes": { "type": "array", "items": { "type": "string" } },
                    "expected_revision": { "type": "integer" }
                },
                "required": ["task_id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let task_id = args.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
            let status = match args.get("status").and_then(|v| v.as_str()) {
                Some(s) => match TeamTaskStatus::parse(s) {
                    Ok(st) => Some(st),
                    Err(e) => return json!({ "success": false, "error": e }),
                },
                None => None,
            };
            let result_summary = args
                .get("result_summary")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let write_scopes = args.get("write_scopes").and_then(|v| v.as_array()).map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            });
            let expected_revision = args.get("expected_revision").and_then(|v| v.as_u64());
            let caller = TeamHub::resolve_caller(ctx, SubagentManager::global());
            match TeamHub::global().update_task(
                &caller.team_id,
                task_id,
                status,
                result_summary,
                write_scopes,
                expected_revision,
                &ctx.data_dir,
            ) {
                Ok((task, unblocked)) => json!({
                    "success": true,
                    "task": task,
                    "unblocked": unblocked,
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subagent::{PersistedSubagent, SubagentState};

    fn temp_dir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("gestu-team-test-{name}-{}", Uuid::new_v4().simple()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    fn make_peer(mgr: &SubagentManager, id: &str, role: &str, parent: &str) {
        mgr.insert_test_worker(PersistedSubagent {
            agent_id: id.into(),
            role: role.into(),
            mode: "readonly".into(),
            model: None,
            effort: None,
            status: SubagentState::Running,
            workspace: ".".into(),
            repo_root: None,
            branch: None,
            browser_profile: None,
            parent_conversation_id: Some(parent.into()),
            turns: 0,
            total_tool_calls: 0,
            total_elapsed_ms: 0,
            created_at_ms: 0,
            turn_started_at_ms: 0,
            updated_at_ms: 0,
            last_prompt: "".into(),
            last_summary: None,
            last_error: None,
            changed_files: None,
            live_tool_calls: 0,
            active_tool: None,
            last_activity: None,
            history: Vec::new(),
        });
    }

    #[test]
    fn peer_messaging_enforces_team_isolation_and_delivers_live() {
        let dir = temp_dir("iso");
        let mgr = SubagentManager::new();
        make_peer(&mgr, "sub-a1", "Backend", "conv-1");
        make_peer(&mgr, "sub-b1", "Frontend", "conv-1");
        make_peer(&mgr, "sub-c2", "Other", "conv-2");

        let mut rx_b = mgr.attach_peer_channel("sub-b1");
        let hub = TeamHub::new();
        let caller_a = TeamCaller {
            team_id: "conv-1".into(),
            caller_id: "sub-a1".into(),
            caller_role: "Backend".into(),
            is_parent: false,
        };
        let ok = hub
            .send_message(&caller_a, "sub-b1", "API is /v1/users", &dir, &mgr)
            .unwrap();
        assert_eq!(ok["live_delivered"], json!(["sub-b1"]));
        let live_msg = rx_b.try_recv().unwrap();
        assert!(live_msg.contains("API is /v1/users"));

        let cross = hub.send_message(&caller_a, "sub-c2", "leak", &dir, &mgr);
        assert!(cross.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_board_supports_cas_unblocking_and_scope_warnings() {
        let dir = temp_dir("board");
        let hub = TeamHub::new();
        let t1 = hub
            .create_task(
                "conv-1",
                "Build API".into(),
                "".into(),
                vec![],
                vec!["src/api".into()],
                &dir,
            )
            .unwrap();
        let t2 = hub
            .create_task(
                "conv-1",
                "Wire UI".into(),
                "".into(),
                vec![t1.id.clone()],
                vec!["src/api/client.rs".into()],
                &dir,
            )
            .unwrap();
        assert_eq!(t2.status, TeamTaskStatus::Blocked);

        let caller_a = TeamCaller {
            team_id: "conv-1".into(),
            caller_id: "sub-a".into(),
            caller_role: "A".into(),
            is_parent: false,
        };
        assert!(hub.claim_task(&caller_a, &t2.id, &dir).is_err());

        let (claimed, _) = hub.claim_task(&caller_a, &t1.id, &dir).unwrap();
        assert_eq!(claimed.revision, 2);
        assert!(
            hub.update_task(
                "conv-1",
                &t1.id,
                Some(TeamTaskStatus::Completed),
                Some("done".into()),
                None,
                Some(1),
                &dir,
            )
            .is_err()
        );
        let (_, unblocked) = hub
            .update_task(
                "conv-1",
                &t1.id,
                Some(TeamTaskStatus::Completed),
                Some("done".into()),
                None,
                Some(2),
                &dir,
            )
            .unwrap();
        assert_eq!(unblocked, vec![t2.id]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
