use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, Timelike, Utc};
use gestu_llm::catalog::service_by_id;
use gestu_llm::engine::{
    ChatTurnEngine, ProviderCandidate, ToolExecutionOutput, ToolExecutor, TurnOptions, TurnParams,
    is_candidate_allowed_in_total_privacy,
};
use gestu_llm::pro::ProManager;
use gestu_llm::prompt::{
    ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant, build_chat_system_prompt,
};
use gestu_llm::stream::{ServiceCredentials, ThinkingDepth, ToolSchema};
use gestu_storage::models::{
    ChatMessage, ChatRole, Commitment, CommitmentStatus, Conversation, HeartbeatLogEntry,
    MessagePart, PersistedMessage, RunKind, RunRecord, RunStatus, ScheduledTask, ToolCallRecord,
};
use gestu_storage::settings::AppSettings;
use gestu_storage::{
    CommitmentStore, ConversationStore, DbError, HeartbeatStore, MemoryStore, RunLedgerStore,
    TaskStore,
};
use gestu_tools::registry::{ToolRegistry, resolve_tool_alias};
use rand::Rng;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::tray::show_windows_toast;

pub const HEARTBEAT_CONVERSATION_ID: &str = "gestu-heartbeat-thread";
const MAX_HEARTBEAT_MESSAGES: usize = 100;

/// Optional callback invoked whenever an overdue unnotified commitment fires in the scheduler.
pub type CommitmentNotifyFn = Arc<dyn Fn(&Commitment) + Send + Sync>;

/// S7a: creates + spawns a scoped dispatch for a project-bound scheduled
/// task (or a webhook trigger) and resolves with the new dispatch
/// (WorkTask) id. Arguments, in order: `project_id`, `prompt`,
/// `preset_id` (`SafetyPreset::id` string, `None` = scheduled default),
/// `title`. Wired in gestu-app `AppController::initialize` to
/// `run_scheduled_dispatch`; gestu-win stays UI/controller-agnostic.
pub type ScheduledDispatchFn = Arc<
    dyn Fn(
            String,
            String,
            Option<String>,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

/// S7a: port-file name (in the app data dir) for the loopback webhook
/// listener — mirrors `debug_server::DEBUG_PORT_FILENAME` (`debug.port`).
pub const WEBHOOK_PORT_FILENAME: &str = "webhook.port";

/// S7a: hard cap on a webhook request (headers + body). Anything larger
/// is rejected with 400 without being buffered whole.
const MAX_WEBHOOK_REQUEST_BYTES: usize = 64 * 1024;

/// Checks for due, unnotified commitments in `store`, invokes `on_due` for each, and marks them
/// notified so they never double-fire. Returns the list of commitments that fired.
pub fn check_due_commitments(
    store: &CommitmentStore,
    commitments_enabled: bool,
    now_ms: i64,
    mut on_due: impl FnMut(&Commitment),
) -> Vec<Commitment> {
    if !commitments_enabled {
        return Vec::new();
    }
    let due = store.due_unnotified(now_ms);
    for commitment in &due {
        on_due(commitment);
        store.mark_notified(&commitment.id, now_ms, true);
    }
    due
}

/// Returns the earliest `due_at_epoch_ms` among open, unnotified commitments so the scheduler
/// wakes promptly when a commitment becomes due instead of waiting for the fallback poll interval.
pub fn next_commitment_wake_epoch_ms(store: &CommitmentStore) -> Option<i64> {
    store
        .list()
        .into_iter()
        .filter(|c| c.status == CommitmentStatus::Open && c.notified_at_epoch_ms.is_none())
        .map(|c| c.due_at_epoch_ms)
        .min()
}

pub struct SchedulerDeps {
    pub settings: AppSettings,
    pub task_store: Arc<TaskStore>,
    pub commitment_store: Arc<CommitmentStore>,
    pub run_ledger: Arc<RunLedgerStore>,
    pub heartbeat_store: Arc<HeartbeatStore>,
    pub memory_store: Arc<MemoryStore>,
    pub engine: Arc<ChatTurnEngine>,
    pub registry: Arc<ToolRegistry>,
    pub pro: Arc<ProManager>,
    /// S7a: scoped-dispatch creation callback for project-bound tasks
    /// (`ScheduledTask::project_id` set) and webhook triggers. `None`
    /// fails bound tasks closed (ledger failure, NO legacy fallback).
    pub dispatch_callback: Option<ScheduledDispatchFn>,
    /// S7a: where to write `PORT=<n>\nTOKEN=<hex>\n` for the loopback
    /// webhook listener (`None` = run it unlisted / don't write a file).
    pub webhook_port_file: Option<PathBuf>,
}

/// Safe unattended `ToolExecutor` policy wrapper for scheduled tasks and heartbeats.
/// Blocks destructive/world tools (shell, desktop control, file delete/write/move/edit,
/// email send/delete, URL launching, task cancellation, soul mutation, and confirmation-gated MCP
/// tools) unless Full Access is on. Shell commands need their own opt-in.
/// Reminder changes always require interactive confirmation.
pub struct UnattendedToolPolicy<E: ToolExecutor + ?Sized> {
    inner: Arc<E>,
    settings: AppSettings,
    calls: std::sync::atomic::AtomicI32,
}

impl<E: ToolExecutor + ?Sized> UnattendedToolPolicy<E> {
    pub fn new(inner: Arc<E>, settings: AppSettings) -> Self {
        Self {
            inner,
            settings,
            calls: Default::default(),
        }
    }

    pub fn is_tool_allowed(&self, tool_name: &str) -> bool {
        let normalized = tool_name.trim().to_ascii_lowercase();
        let canonical = resolve_tool_alias(&normalized);
        if gestu_tools::registry::ToolPolicy::is_commitment_write(canonical)
            || gestu_tools::registry::ToolPolicy::attended_only(canonical)
        {
            return false;
        }
        if gestu_tools::registry::ToolPolicy::is_shell(canonical) {
            return self.settings.unattended_shell_enabled();
        }
        if gestu_tools::gates::is_effective_full_access(&self.settings) {
            return true;
        }
        if is_unattended_safe_world_tool(canonical) {
            return true;
        }
        if is_unattended_blocked_tool(canonical) {
            return false;
        }
        !self.inner.is_write_tool(canonical)
    }
}

fn is_unattended_safe_world_tool(canonical_name: &str) -> bool {
    matches!(
        canonical_name,
        "send_notification"
            | "schedule_task"
            | "team_send_message"
            | "send_message"
            | "team_inbox"
            | "team_task_create"
            | "team_task_list"
            | "team_task_claim"
            | "team_task_update"
            | "memory_store"
            | "memory_learn"
            | "memory_reinforce"
            | "memory_forget"
            | "memory_log"
            | "update_notes"
            | "todo_write"
    )
}

fn is_unattended_blocked_tool(canonical_name: &str) -> bool {
    canonical_name.starts_with("desktop_")
        || canonical_name.starts_with("browser_")
        || matches!(
            canonical_name,
            "execute_shell_command"
                | "bg_start"
                | "bg_stop"
                | "git_commit"
                | "subagent"
                | "fs_delete"
                | "fs_move"
                | "fs_write"
                | "fs_edit"
                | "fs_mkdir"
                | "send_email"
                | "delete_email"
                | "setup_email"
                | "open_url"
                | "cancel_task"
                | "update_soul"
                | "promote_learning"
        )
}

impl<E: ToolExecutor + ?Sized> ToolExecutor for UnattendedToolPolicy<E> {
    fn tool_schemas(&self) -> Vec<ToolSchema> {
        self.tool_schemas_for(false)
    }

    fn tool_schemas_for(&self, is_local: bool) -> Vec<ToolSchema> {
        self.inner
            .tool_schemas_for(is_local)
            .into_iter()
            .filter(|schema| self.is_tool_allowed(&schema.name))
            .collect()
    }

    fn is_write_tool(&self, name: &str) -> bool {
        self.inner.is_write_tool(name)
    }

    fn execute_tool<'a>(
        &'a self,
        call: &'a ToolCallRecord,
    ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
        Box::pin(async move {
            if !self.is_tool_allowed(&call.name) {
                return ToolExecutionOutput {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: json!({
                        "success": false,
                        "error": format!(
                            "Blocked by unattended ToolPolicy: '{}' is not allowed in this job. Review unattended permissions in Settings → Tools.",
                            call.name
                        )
                    })
                    .to_string(),
                    succeeded: false,
                    duration_ms: 0,
                };
            }
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.execute_tool(call).await
        })
    }
}

/// Runs due scheduled tasks (`TaskStore`), periodic heartbeats (`HeartbeatStore`), and overdue
/// commitment notifications (`CommitmentStore`) until `shutdown` flips true.
pub fn spawn_scheduler(deps: Arc<SchedulerDeps>, shutdown: watch::Receiver<bool>) {
    spawn_scheduler_with_db(deps, None, shutdown);
}

/// Same as `spawn_scheduler`, additionally persisting completed Heartbeat replies into a dedicated
/// Heartbeat conversation (`type = "heartbeat"`) when `conversations_db` is supplied.
pub fn spawn_scheduler_with_db(
    deps: Arc<SchedulerDeps>,
    conversations_db: Option<Arc<ConversationStore>>,
    shutdown: watch::Receiver<bool>,
) {
    spawn_scheduler_with_callbacks(deps, conversations_db, None, shutdown);
}

/// Same as [`spawn_scheduler_with_db`], with an optional `on_commitment_due` callback invoked
/// alongside Windows toast delivery whenever a due unnotified commitment fires.
pub fn spawn_scheduler_with_callbacks(
    deps: Arc<SchedulerDeps>,
    conversations_db: Option<Arc<ConversationStore>>,
    on_commitment_due: Option<CommitmentNotifyFn>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        // S7a: loopback webhook trigger runs alongside the scheduler
        // loop (same shutdown watch). Only started when a dispatch
        // callback exists — without one there is nothing to trigger.
        if let Some(cb) = deps.dispatch_callback.clone() {
            // NOTE: spawn_webhook_listener is async (binds + serves);
            // it must be spawned, not just called (futures are lazy).
            tokio::spawn(spawn_webhook_listener(
                cb,
                Some(deps.run_ledger.clone()),
                deps.webhook_port_file.clone(),
                shutdown.clone(),
            ));
        }
        let mut rev_rx = deps.task_store.subscribe_revisions();
        loop {
            if *shutdown.borrow() {
                break;
            }
            let now_ms = Utc::now().timestamp_millis();

            // 1. Check due unnotified commitments (respecting commitments_enabled)
            check_due_commitments(
                &deps.commitment_store,
                deps.settings.is_commitments_enabled(),
                now_ms,
                |c| {
                    show_windows_toast("Gestu Reminder", &c.text);
                    if let Some(cb) = &on_commitment_due {
                        cb(c);
                    }
                },
            );

            // 2. Claim & run due scheduled tasks
            // Leave local jobs pending while their model is paused. Never send
            // them to a cloud provider just because voice owns the local slot.
            let paused = build_unattended_candidates(&deps).first().is_some_and(|c| {
                c.service.is_on_device
                    && deps
                        .engine
                        .local_llama()
                        .is_some_and(|engine| !engine.permits(&c.credentials.model_id))
            });
            let reason =
                "Interrupted before completion. Prior actions are unknown. Review before retrying.";
            for task in deps.task_store.recover_interrupted(now_ms, reason) {
                deps.run_ledger.append(RunRecord {
                    id: Uuid::new_v4().to_string(),
                    task_id: Some(task.id),
                    task_description: task.description,
                    kind: RunKind::Scheduled,
                    started_at_epoch_ms: task.running_since_epoch_ms,
                    ended_at_epoch_ms: now_ms,
                    status: RunStatus::Failed,
                    summary: reason.into(),
                    tool_call_count: 0,
                    input_tokens: None,
                    output_tokens: None,
                    error_kind: Some("interrupted".into()),
                    notification_delivered: false,
                });
            }
            // Claim only the job about to run. A pause or exit must leave the rest untouched.
            let due_tasks = deps.task_store.claim_batch(now_ms, !paused, 1);
            for task in due_tasks {
                execute_scheduled_task(&deps, &task).await;
            }

            // 3. Check periodic heartbeat
            let hb_cfg = deps.heartbeat_store.config();
            if hb_cfg.enabled && !paused {
                let local_hour = Local::now().hour() as i32;
                let in_active_hours = if hb_cfg.active_hours_start <= hb_cfg.active_hours_end {
                    local_hour >= hb_cfg.active_hours_start && local_hour < hb_cfg.active_hours_end
                } else {
                    local_hour >= hb_cfg.active_hours_start || local_hour < hb_cfg.active_hours_end
                };
                // Clamp before multiplying: a corrupt/huge interval_minutes must
                // not overflow i64 (wrap → negative → heartbeat fires every loop).
                let effective_interval_min = gestu_llm::pro::effective_heartbeat_interval_minutes(
                    hb_cfg.interval_minutes.min(100_000).max(15) as i64,
                    &deps.settings,
                    now_ms,
                );
                let interval_ms = effective_interval_min * 60_000;
                if in_active_hours && now_ms - hb_cfg.last_heartbeat_attempt_epoch_ms >= interval_ms
                {
                    execute_heartbeat(&deps, conversations_db.as_deref()).await;
                }
            }

            // Sleep until earliest task or commitment wake deadline, or task-revision change
            let task_wake = if paused {
                Some(now_ms + 15_000)
            } else {
                deps.task_store.next_wake_epoch_ms()
            };
            let commitment_wake = if deps.settings.is_commitments_enabled() {
                next_commitment_wake_epoch_ms(&deps.commitment_store)
            } else {
                None
            };
            let earliest = match (task_wake, commitment_wake) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let next_wake = earliest
                .map(|t| (t - Utc::now().timestamp_millis()).clamp(250, 30_000) as u64)
                .unwrap_or(15_000);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(next_wake)) => {}
                _ = rev_rx.changed() => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        debug!("TaskScheduler stopped");
    });
}

/// Appends one Heartbeat prompt/reply pair to the dedicated `type = "heartbeat"` conversation.
pub fn persist_heartbeat_turn(
    db: &ConversationStore,
    prompt: &str,
    reply: &str,
    start_ms: i64,
    end_ms: i64,
) -> Result<(), DbError> {
    let existing = db
        .list_conversations()?
        .into_iter()
        .find(|c| c.r#type == Conversation::TYPE_HEARTBEAT || c.id == HEARTBEAT_CONVERSATION_ID);

    let mut conv = existing.unwrap_or_else(|| Conversation {
        id: HEARTBEAT_CONVERSATION_ID.to_string(),
        messages: Vec::new(),
        created_at: start_ms,
        updated_at: end_ms,
        title: "Heartbeat".to_string(),
        r#type: Conversation::TYPE_HEARTBEAT.to_string(),
        shell_transcript: Vec::new(),
        pinned: false,
        folder_id: None,
        archived: false,
        pinned_notes: String::new(),
        project_id: None,
        worktree_id: None,
        work_task_id: None,
    });

    conv.messages.push(PersistedMessage {
        id: Uuid::new_v4().to_string(),
        role: "user".to_string(),
        content: prompt.to_string(),
        attachments: vec![],
        ui_submission: None,
        is_thinking: false,
        reasoning_content: None,
        tool_calls: vec![],
        tool_call_id: None,
        tool_name: None,
        tool_duration_ms: None,
        timestamp_epoch_ms: start_ms,
        responses_id: None,
        stat: None,
        created_files: vec![],
        generated_images: vec![],
        story_notes: None,
        mime_type: None,
        data: None,
        file_name: None,
    });

    conv.messages.push(PersistedMessage {
        id: Uuid::new_v4().to_string(),
        role: "assistant".to_string(),
        content: reply.to_string(),
        attachments: vec![],
        ui_submission: None,
        is_thinking: false,
        reasoning_content: None,
        tool_calls: vec![],
        tool_call_id: None,
        tool_name: None,
        tool_duration_ms: None,
        timestamp_epoch_ms: end_ms,
        responses_id: None,
        stat: None,
        created_files: vec![],
        generated_images: vec![],
        story_notes: None,
        mime_type: None,
        data: None,
        file_name: None,
    });

    if conv.messages.len() > MAX_HEARTBEAT_MESSAGES {
        let excess = conv.messages.len() - MAX_HEARTBEAT_MESSAGES;
        conv.messages.drain(0..excess);
    }
    conv.updated_at = end_ms;
    db.upsert_conversation(&conv)
}

async fn execute_scheduled_task(deps: &SchedulerDeps, task: &ScheduledTask) {
    let start_ms = Utc::now().timestamp_millis();

    // S7a: project-bound tasks dispatch a scoped WorkTask instead of the
    // legacy unattended turn. Fail-closed: a missing callback or a
    // callback error records a ledger FAILURE and returns — there is
    // deliberately NO legacy fallback, because silently running the
    // prompt through the unscoped unattended executor would escape the
    // project root + safety preset the binding promised when the user
    // scheduled it (and the failure stays visible in the ledger).
    if let Some(project_id) = task.project_id.as_deref() {
        let (status, summary, error_kind) = match &deps.dispatch_callback {
            None => (
                RunStatus::Failed,
                "Project-bound scheduled task has no dispatch callback configured; \
                 failing closed instead of running the legacy unattended turn."
                    .to_string(),
                Some("dispatch_unavailable".to_string()),
            ),
            Some(cb) => {
                // Callback arg order: project_id, prompt, preset_id, title.
                match cb(
                    project_id.to_string(),
                    task.prompt.clone(),
                    task.safety_preset.clone(),
                    task.description.clone(),
                )
                .await
                {
                    Ok(dispatch_id) => (
                        RunStatus::Ok,
                        format!("Scheduled dispatch {dispatch_id} started"),
                        None,
                    ),
                    Err(e) => (
                        RunStatus::Failed,
                        format!("Scheduled dispatch failed to start: {e}"),
                        Some("dispatch_error".to_string()),
                    ),
                }
            }
        };
        let success = status == RunStatus::Ok;
        let end_ms = Utc::now().timestamp_millis();
        deps.task_store
            .finish_attempt(&task.id, end_ms, success, &summary, false);
        deps.run_ledger.append(RunRecord {
            id: Uuid::new_v4().to_string(),
            task_id: Some(task.id.clone()),
            task_description: task.description.clone(),
            kind: RunKind::Scheduled,
            started_at_epoch_ms: start_ms,
            ended_at_epoch_ms: end_ms,
            status,
            summary,
            tool_call_count: 0,
            input_tokens: None,
            output_tokens: None,
            error_kind,
            notification_delivered: false,
        });
        return;
    }

    let candidates = build_unattended_candidates(deps);
    if candidates.is_empty() {
        let reason = if deps.settings.total_privacy_mode() {
            "No local/loopback service available under Total Privacy Mode"
        } else {
            "No configured service"
        };
        deps.task_store
            .complete_task_run(&task.id, start_ms, false, reason);
        deps.run_ledger.append(RunRecord {
            id: Uuid::new_v4().to_string(),
            task_id: Some(task.id.clone()),
            task_description: task.description.clone(),
            kind: RunKind::Scheduled,
            started_at_epoch_ms: start_ms,
            ended_at_epoch_ms: start_ms,
            status: RunStatus::Failed,
            summary: reason.into(),
            tool_call_count: 0,
            input_tokens: None,
            output_tokens: None,
            error_kind: Some("no_service".into()),
            notification_delivered: false,
        });
        return;
    }

    let prompt_text = format!("[Scheduled Task: {}]\n{}", task.description, task.prompt);
    let user_msg = ChatMessage {
        id: Uuid::new_v4().to_string(),
        role: ChatRole::User,
        parts: vec![MessagePart::Text(prompt_text.clone())],
        attachments: vec![],
        ui_submission: None,
        pending: false,
        fallback_service_name: None,
        status_note: false,
        responses_id: None,
        timestamp_epoch_ms: start_ms,
        stat: None,
        created_files: vec![],
    };

    let sys = build_unattended_system_prompt(deps, &candidates[0], false, Some(&prompt_text));
    let policy = UnattendedToolPolicy::new(deps.registry.clone(), deps.settings.clone());
    let options = TurnOptions {
        total_privacy: Some(deps.settings.total_privacy_mode()),
        wire_tap_agent: Some("main/scheduler".to_string()),
        ..Default::default()
    };
    let res = deps
        .engine
        .run_turn_with_options(
            TurnParams {
                candidates,
                history: vec![user_msg],
                system_prompt: Some(sys),
                request_timeout: Some(Duration::from_secs(120)),
                allow_tools: true,
            },
            Some(&policy),
            None,
            None,
            options,
        )
        .await;

    let end_ms = Utc::now().timestamp_millis();
    match res {
        Ok(msgs) => {
            let reply = msgs.last().map(|m| m.text()).unwrap_or_default();
            let preview: String = reply.chars().take(240).collect();
            deps.task_store
                .complete_task_run(&task.id, end_ms, true, &preview);
            deps.run_ledger.append(RunRecord {
                id: Uuid::new_v4().to_string(),
                task_id: Some(task.id.clone()),
                task_description: task.description.clone(),
                kind: RunKind::Scheduled,
                started_at_epoch_ms: start_ms,
                ended_at_epoch_ms: end_ms,
                status: RunStatus::Ok,
                summary: preview.clone(),
                tool_call_count: policy.calls.load(std::sync::atomic::Ordering::Relaxed),
                input_tokens: None,
                output_tokens: None,
                error_kind: None,
                notification_delivered: true,
            });
            show_windows_toast(&task.description, &preview);
        }
        Err(err) => {
            let msg = err.to_string();
            warn!(task_id = %task.id, error = %msg, "scheduled task failed");
            let calls = policy.calls.load(std::sync::atomic::Ordering::Relaxed);
            // Only transient failures before any tool invocation can be replayed safely.
            use gestu_llm::stream::LlmError;
            let transient = matches!(
                err,
                LlmError::Connection(_)
                    | LlmError::TransientServer { .. }
                    | LlmError::RateLimited(_)
            );
            deps.task_store
                .finish_attempt(&task.id, end_ms, false, &msg, calls == 0 && transient);
            deps.run_ledger.append(RunRecord {
                id: Uuid::new_v4().to_string(),
                task_id: Some(task.id.clone()),
                task_description: task.description.clone(),
                kind: RunKind::Scheduled,
                started_at_epoch_ms: start_ms,
                ended_at_epoch_ms: end_ms,
                status: RunStatus::Failed,
                summary: msg,
                tool_call_count: calls,
                input_tokens: None,
                output_tokens: None,
                error_kind: Some("turn_error".into()),
                notification_delivered: false,
            });
        }
    }
}

async fn execute_heartbeat(deps: &SchedulerDeps, conversations_db: Option<&ConversationStore>) {
    let start_ms = Utc::now().timestamp_millis();
    let mut cfg = deps.heartbeat_store.config();
    cfg.last_heartbeat_attempt_epoch_ms = start_ms;
    deps.heartbeat_store.set_config(&cfg);

    let candidates = build_unattended_candidates(deps);
    if candidates.is_empty() {
        heartbeat_failure(
            deps,
            start_ms,
            "No service available for heartbeat".into(),
            0,
        );
        return;
    }

    let hb_prompt = if gestu_llm::pro::is_feature_locked(
        gestu_llm::pro::ProFeature::HeartbeatCustomization,
        &deps.settings,
        start_ms,
    ) {
        String::new()
    } else {
        deps.heartbeat_store.prompt()
    };
    let user_msg = ChatMessage {
        id: Uuid::new_v4().to_string(),
        role: ChatRole::User,
        parts: vec![MessagePart::Text(hb_prompt.clone())],
        attachments: vec![],
        ui_submission: None,
        pending: false,
        fallback_service_name: None,
        status_note: false,
        responses_id: None,
        timestamp_epoch_ms: start_ms,
        stat: None,
        created_files: vec![],
    };

    let sys = build_unattended_system_prompt(
        deps,
        &candidates[0],
        conversations_db.is_some(),
        Some(&hb_prompt),
    );
    let policy = UnattendedToolPolicy::new(deps.registry.clone(), deps.settings.clone());
    let options = TurnOptions {
        total_privacy: Some(deps.settings.total_privacy_mode()),
        wire_tap_agent: Some("main/heartbeat".to_string()),
        ..Default::default()
    };
    let res = deps
        .engine
        .run_turn_with_options(
            TurnParams {
                candidates,
                history: vec![user_msg],
                system_prompt: Some(sys),
                request_timeout: Some(Duration::from_secs(120)),
                allow_tools: true,
            },
            Some(&policy),
            None,
            None,
            options,
        )
        .await;

    let end_ms = Utc::now().timestamp_millis();
    match res {
        Ok(msgs) => {
            cfg.last_heartbeat_epoch_ms = end_ms;
            cfg.consecutive_failures = 0;
            deps.heartbeat_store.set_config(&cfg);
            deps.heartbeat_store.append_log(HeartbeatLogEntry {
                timestamp_epoch_ms: end_ms,
                success: true,
                error: None,
            });
            let reply = msgs.last().map(|m| m.text()).unwrap_or_default();
            if let Some(db) = conversations_db
                && !reply.trim().is_empty()
                && let Err(e) = persist_heartbeat_turn(db, &hb_prompt, &reply, start_ms, end_ms)
            {
                warn!(error = %e, "failed persisting heartbeat turn");
            }
            deps.run_ledger.append(RunRecord {
                id: Uuid::new_v4().to_string(),
                task_id: None,
                task_description: "Heartbeat check".into(),
                kind: RunKind::Heartbeat,
                started_at_epoch_ms: start_ms,
                ended_at_epoch_ms: end_ms,
                status: RunStatus::Ok,
                summary: reply.chars().take(240).collect(),
                tool_call_count: policy.calls.load(std::sync::atomic::Ordering::Relaxed),
                input_tokens: None,
                output_tokens: None,
                error_kind: None,
                notification_delivered: false,
            });
        }
        Err(err) => {
            heartbeat_failure(
                deps,
                start_ms,
                err.to_string(),
                policy.calls.load(std::sync::atomic::Ordering::Relaxed),
            );
        }
    }
}

fn heartbeat_failure(deps: &SchedulerDeps, start: i64, reason: String, calls: i32) {
    let end = Utc::now().timestamp_millis();
    let mut cfg = deps.heartbeat_store.config();
    cfg.consecutive_failures = cfg.consecutive_failures.saturating_add(1);
    deps.heartbeat_store.set_config(&cfg);
    deps.heartbeat_store.append_log(HeartbeatLogEntry {
        timestamp_epoch_ms: end,
        success: false,
        error: Some(reason.clone()),
    });
    deps.run_ledger.append(RunRecord {
        id: Uuid::new_v4().to_string(),
        task_id: None,
        task_description: "Heartbeat check".into(),
        kind: RunKind::Heartbeat,
        started_at_epoch_ms: start,
        ended_at_epoch_ms: end,
        status: RunStatus::Failed,
        summary: reason,
        tool_call_count: calls,
        input_tokens: None,
        output_tokens: None,
        error_kind: Some("heartbeat_error".into()),
        notification_delivered: false,
    });
}

// ---------------------------------------------------------------------------
// S7a: loopback webhook trigger
// ---------------------------------------------------------------------------

/// Handle for a running webhook listener (ephemeral port + bearer token).
pub struct WebhookHandle {
    pub port: u16,
    pub token: String,
    join: tokio::task::JoinHandle<()>,
}

impl WebhookHandle {
    pub fn abort(&self) {
        self.join.abort();
    }
}

#[derive(Debug, Deserialize)]
struct WebhookTriggerRequest {
    project_id: String,
    prompt: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    preset: Option<String>,
}

/// Binds `127.0.0.1:0`, writes the port file when asked, and serves
/// `POST /trigger/<token>` until `shutdown` flips true.
///
/// Loopback-only on purpose: LAN exposure would let any device on the
/// network (with the token) drive dispatches, so binding beyond
/// 127.0.0.1 is a deliberate future decision, not a default. The token
/// is 32 random bytes hex-encoded (same `rand`+`hex` deps and
/// `PORT=`/`TOKEN=` file shape as the debug server) and is compared
/// in constant time. A bind failure warns and yields `None` — the
/// scheduler itself keeps running without the webhook.
///
/// `run_ledger` (when set) receives one [`RunRecord`] per dispatch
/// attempt, mirroring the project-bound scheduled path in
/// `execute_scheduled_task`; ledgering never alters the response.
pub async fn spawn_webhook_listener(
    callback: ScheduledDispatchFn,
    run_ledger: Option<Arc<RunLedgerStore>>,
    port_file: Option<PathBuf>,
    mut shutdown: watch::Receiver<bool>,
) -> Option<WebhookHandle> {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            warn!(error = %e, "webhook listener bind failed; continuing without webhook");
            return None;
        }
    };
    let port = listener.local_addr().ok()?.port();
    let mut token_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut token_bytes);
    let token = hex::encode(token_bytes);

    if let Some(path) = &port_file {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(path, format!("PORT={port}\nTOKEN={token}\n")) {
            warn!(error = %e, path = %path.display(), "failed writing webhook port file");
        } else {
            crate::file_acl::tighten_private_file_acl(path);
        }
    }

    let cb = Some(callback);
    let handle_token = token.clone();
    let join = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    match changed {
                        Err(_) => break, // sender dropped: shut down
                        Ok(()) if *shutdown.borrow() => break,
                        Ok(()) => continue,
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let token = token.clone();
                            let cb = cb.clone();
                            let ledger = run_ledger.clone();
                            tokio::spawn(handle_webhook_connection(stream, token, cb, ledger));
                        }
                        Err(e) => {
                            warn!(error = %e, "webhook accept failed");
                            break;
                        }
                    }
                }
            }
        }
    });

    Some(WebhookHandle {
        port,
        token: handle_token,
        join,
    })
}

enum WebhookRead {
    Request {
        method: String,
        path: String,
        body: Vec<u8>,
    },
    TooLarge,
    Closed,
}

async fn read_webhook_request(stream: &mut TcpStream) -> WebhookRead {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_WEBHOOK_REQUEST_BYTES {
                    return WebhookRead::TooLarge;
                }
                if let Some(parsed) = parse_webhook_request(&buf) {
                    return parsed;
                }
            }
            Err(_) => break,
        }
    }
    // EOF: accept whatever arrived if it parses as a complete request.
    parse_webhook_request(&buf).unwrap_or(WebhookRead::Closed)
}

/// Parses once headers + the full `Content-Length` body are buffered.
/// Returns `None` while more bytes are still needed.
fn parse_webhook_request(buf: &[u8]) -> Option<WebhookRead> {
    let header_end = find_subslice(buf, b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let path = target.split('?').next().unwrap_or(&target).to_string();

    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse::<usize>().unwrap_or(0);
        }
    }
    if content_length > MAX_WEBHOOK_REQUEST_BYTES {
        return Some(WebhookRead::TooLarge);
    }
    let body_start = header_end + 4;
    if buf.len() < body_start + content_length {
        return None; // body incomplete; keep reading
    }
    Some(WebhookRead::Request {
        method,
        path,
        body: buf[body_start..body_start + content_length].to_vec(),
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn handle_webhook_connection(
    mut stream: TcpStream,
    token: String,
    callback: Option<ScheduledDispatchFn>,
    run_ledger: Option<Arc<RunLedgerStore>>,
) {
    let read =
        tokio::time::timeout(Duration::from_secs(5), read_webhook_request(&mut stream)).await;
    let (status, body) = match read {
        Err(_) => return, // 5s read timeout: drop the connection silently
        Ok(WebhookRead::Closed) => return,
        Ok(WebhookRead::TooLarge) => (400, json!({ "error": "request too large" }).to_string()),
        Ok(WebhookRead::Request { method, path, body }) => {
            route_webhook_trigger(
                &method,
                &path,
                &body,
                &token,
                callback,
                run_ledger.as_deref(),
            )
            .await
        }
    };
    write_webhook_response(&mut stream, status, &body).await;
    // Graceful close: if the client sent more than we read (oversize
    // triggers), dropping the socket with unread bytes pending makes
    // the OS send RST, which can clobber the response just written.
    // Half-close our write side, then briefly drain whatever remains.
    use tokio::io::AsyncWriteExt as _;
    let _ = stream.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_millis(200), async {
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
}

/// Builds the ledger record for one webhook dispatch attempt.
///
/// Mirrors the project-bound scheduled path in `execute_scheduled_task`
/// exactly, except `kind` is [`RunKind::Manual`] (webhook runs are
/// manually triggered, not scheduled): the status/summary/error_kind
/// are decided at acceptance time from the dispatch callback's return
/// (`Ok` = dispatch started, recorded immediately — completion of the
/// spawned WorkTask is NOT awaited or recorded here, just as the
/// scheduled path records "dispatch started" rather than run
/// completion), and the remaining fields are the scheduled path's
/// (zero tool calls, no token counts, no notification).
fn webhook_run_record(
    task_id: Option<String>,
    task_description: String,
    started_at_epoch_ms: i64,
    ended_at_epoch_ms: i64,
    status: RunStatus,
    summary: String,
    error_kind: Option<String>,
) -> RunRecord {
    RunRecord {
        id: Uuid::new_v4().to_string(),
        task_id,
        task_description,
        kind: RunKind::Manual,
        started_at_epoch_ms,
        ended_at_epoch_ms,
        status,
        summary,
        tool_call_count: 0,
        input_tokens: None,
        output_tokens: None,
        error_kind,
        notification_delivered: false,
    }
}

/// Appends a webhook record when a ledger is wired. `RunLedgerStore::
/// append` is infallible by contract (it swallows serialization/persist
/// failures internally, like every scheduled-path append) and this
/// helper adds no failure path of its own, so a ledger problem can
/// never fail or alter the webhook response.
fn ledger_webhook_run(run_ledger: Option<&RunLedgerStore>, record: RunRecord) {
    if let Some(ledger) = run_ledger {
        ledger.append(record);
    }
}

async fn route_webhook_trigger(
    method: &str,
    path: &str,
    body: &[u8],
    token: &str,
    callback: Option<ScheduledDispatchFn>,
    run_ledger: Option<&RunLedgerStore>,
) -> (u16, String) {
    // Route is exactly POST /trigger/<token>; anything else (wrong
    // token, other path, other method) is a flat 404 so the listener
    // does not leak which part was wrong.
    let presented = path.strip_prefix("/trigger/");
    let token_ok = presented
        .is_some_and(|p| crate::single_instance::constant_time_eq(p.as_bytes(), token.as_bytes()));
    if method != "POST" || !token_ok {
        return (404, json!({ "error": "not found" }).to_string());
    }

    let req: WebhookTriggerRequest = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => {
            return (
                400,
                json!({ "error": format!("invalid trigger request: {e}") }).to_string(),
            );
        }
    };
    if req.project_id.trim().is_empty() || req.prompt.trim().is_empty() {
        return (
            400,
            json!({ "error": "project_id and prompt are required" }).to_string(),
        );
    }
    // Ledger description: the trigger title when present, else the
    // prompt's first non-empty line (truncated), else a fixed label.
    // Captured before `req` fields move into the callback below; the
    // callback still receives the title exactly as before.
    let title = req.title.clone().unwrap_or_default();
    let task_description = if title.trim().is_empty() {
        req.prompt
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| l.chars().take(120).collect::<String>())
            .unwrap_or_else(|| "Webhook dispatch".to_string())
    } else {
        title.clone()
    };
    let started_ms = Utc::now().timestamp_millis();
    let Some(cb) = callback else {
        ledger_webhook_run(
            run_ledger,
            webhook_run_record(
                None,
                task_description,
                started_ms,
                Utc::now().timestamp_millis(),
                RunStatus::Failed,
                "Webhook dispatch has no dispatch callback configured; failing closed.".to_string(),
                Some("dispatch_unavailable".to_string()),
            ),
        );
        return (503, json!({ "error": "dispatch unavailable" }).to_string());
    };
    // Callback arg order: project_id, prompt, preset_id, title.
    let result = cb(req.project_id, req.prompt, req.preset, title).await;
    let ended_ms = Utc::now().timestamp_millis();
    match result {
        Ok(task_id) => {
            // Recorded at acceptance, mirroring the scheduled path:
            // the dispatch has started; its eventual completion is
            // not tracked here. `task_id` is the dispatch (WorkTask)
            // id returned to the caller as `task_id` in the 202 body.
            ledger_webhook_run(
                run_ledger,
                webhook_run_record(
                    Some(task_id.clone()),
                    task_description,
                    started_ms,
                    ended_ms,
                    RunStatus::Ok,
                    format!("Webhook dispatch {task_id} started"),
                    None,
                ),
            );
            (202, json!({ "task_id": task_id }).to_string())
        }
        // Dispatch rejected the trigger (e.g. project gone) — a
        // client-visible validation failure, reported verbatim.
        Err(e) => {
            ledger_webhook_run(
                run_ledger,
                webhook_run_record(
                    None,
                    task_description,
                    started_ms,
                    ended_ms,
                    RunStatus::Failed,
                    format!("Webhook dispatch failed to start: {e}"),
                    Some("dispatch_error".to_string()),
                ),
            );
            (400, json!({ "error": e }).to_string())
        }
    }
}

async fn write_webhook_response(stream: &mut TcpStream, status: u16, body: &str) {
    let status_text = match status {
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.flush().await;
}

pub fn build_unattended_candidates(deps: &SchedulerDeps) -> Vec<ProviderCandidate> {
    build_unattended_candidates_from_settings(&deps.settings, &deps.pro)
}

pub fn build_unattended_candidates_from_settings(
    settings: &AppSettings,
    pro: &ProManager,
) -> Vec<ProviderCandidate> {
    let total_privacy = settings.total_privacy_mode();
    let mut out = Vec::new();
    for inst in settings.configured_service_instances() {
        let snapshot = settings.instance_snapshot(&inst.instance_id);
        if !snapshot.enabled() || !snapshot.matches_instance(&inst, false) {
            continue;
        }
        let svc = service_by_id(&inst.service_id);
        let managed_url = if total_privacy {
            None
        } else {
            pro.managed_base_url_for_snapshot(&inst, &snapshot)
        };
        if inst.instance_id == gestu_llm::pro::PAID_MANAGED_INSTANCE_ID
            && (managed_url.is_none() || !snapshot.is_current())
        {
            continue;
        }
        if inst.instance_id == gestu_llm::pro::FREE_MANAGED_INSTANCE_ID
            || settings
                .get_string(gestu_storage::settings::KEY_FREE_MANAGED_INSTANCE_ID)
                .as_deref()
                == Some(inst.instance_id.as_str())
        {
            // A live user must opt in. Never route unattended background work to Free managed cloud.
            continue;
        }
        let api_key = if managed_url.is_some() {
            pro.virtual_key()
        } else {
            snapshot.api_key().to_owned()
        };
        let model_id = if svc.is_on_device
            && snapshot.is_current()
            && !settings
                .local_engine_launch_config()
                .selected_local_model_id
                .is_empty()
        {
            settings
                .local_engine_launch_config()
                .selected_local_model_id
        } else if managed_url.is_some() {
            pro.managed_prompt_alias_for_snapshot(&inst, &snapshot)
                .unwrap_or_else(|| snapshot.effective_model_id().to_owned())
        } else {
            snapshot.effective_model_id().to_owned()
        };
        let base_url = managed_url
            .clone()
            .unwrap_or_else(|| snapshot.base_url().to_owned());

        let candidate = ProviderCandidate {
            instance_id: inst.instance_id.clone(),
            service: svc,
            credentials: ServiceCredentials {
                api_key,
                model_id,
                base_url,
                thinking_effort: ThinkingDepth::High.wire_value().to_string(),
                is_managed_route: managed_url.is_some(),
                is_free_managed_route: false,
            },
            fallback_display_name: None,
        };

        if total_privacy && !is_candidate_allowed_in_total_privacy(&candidate) {
            continue;
        }
        out.push(candidate);
    }
    out
}

fn prompt_requests_gestu_ui(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    [
        "gestu-ui",
        "gestu_ui",
        "gestu ui",
        "gestu-widget",
        "gestu_widget",
        "gestu-art",
        "gestu_art",
        "interactive card",
        "live widget",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn build_unattended_system_prompt(
    deps: &SchedulerDeps,
    active: &ProviderCandidate,
    targets_chat: bool,
    user_prompt: Option<&str>,
) -> String {
    let memory_enabled = deps.settings.is_memory_enabled();
    let memory_writes_paused = !deps.settings.is_memory_writes_enabled();
    let all_mem = if memory_enabled {
        deps.memory_store.get_all_memories()
    } else {
        Vec::new()
    };
    let (mut general, mut pref, mut learn, mut err) = (vec![], vec![], vec![], vec![]);
    for m in all_mem {
        match m.category {
            gestu_storage::models::MemoryCategory::General => general.push(m),
            gestu_storage::models::MemoryCategory::Preference => pref.push(m),
            gestu_storage::models::MemoryCategory::Learning => learn.push(m),
            gestu_storage::models::MemoryCategory::Error => err.push(m),
        }
    }
    let hb_additions = deps.task_store.heartbeat_additions();
    let folders: Vec<String> = deps
        .settings
        .shared_folders()
        .into_iter()
        .map(|f| f.path)
        .collect();
    let is_local = gestu_llm::catalog::is_local_endpoint(&active.service, &active.credentials);
    let variant = if is_local {
        SystemPromptVariant::ChatLocal
    } else {
        SystemPromptVariant::ChatRemote
    };
    let (cat, loaded) = deps.registry.catalog_sections_for(is_local);
    let dynamic_ui = targets_chat || user_prompt.is_some_and(prompt_requests_gestu_ui);
    let vector_art = dynamic_ui && deps.settings.vector_art_enabled();
    let rt = ChatPromptRuntimeContext {
        platform: "Windows".into(),
        model_id: active.credentials.model_id.clone(),
        provider_name: active.service.display_name.to_string(),
    };
    build_chat_system_prompt(&ChatSystemPromptParams {
        variant: Some(variant),
        soul: &deps.settings.soul_text(),
        has_tools: true,
        memory_enabled,
        memory_writes_paused,
        scheduling_enabled: deps.settings.is_scheduling_enabled(),
        memory_instructions: &deps.settings.memory_instructions(),
        general_memories: &general,
        preference_memories: &pref,
        learning_memories: &learn,
        error_memories: &err,
        heartbeat_additions: &hb_additions,
        shared_folders: &folders,
        on_managed_route: active.credentials.is_managed_route,
        tool_catalog_section: cat.as_deref(),
        loaded_tools_section: loaded.as_deref(),
        pinned_notes: None,
        runtime: Some(&rt),
        dynamic_ui,
        vector_art,
        user_prompt,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use gestu_crypto::InMemorySettings;
    use gestu_llm::pro::ProKeyProvisioner;
    use gestu_storage::models::{RunStatus as Status, TaskStatus, TaskTrigger};
    use gestu_storage::settings::AppSettings;
    use gestu_storage::{HeartbeatStore, TrustLedgerStore};
    use gestu_tools::registry::ToolContext;

    type CallLog = Arc<Mutex<Vec<(String, String, Option<String>, String)>>>;

    fn test_deps(
        callback: Option<ScheduledDispatchFn>,
    ) -> (Arc<SchedulerDeps>, Arc<TaskStore>, Arc<RunLedgerStore>) {
        let dir = std::env::temp_dir().join(format!("gestu-sched-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let task_store = Arc::new(TaskStore::new(settings.clone()));
        let commitment_store = Arc::new(CommitmentStore::new(settings.clone()));
        let memory_store = Arc::new(MemoryStore::new(settings.clone()));
        let run_ledger = Arc::new(RunLedgerStore::new(settings.clone()));
        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: dir,
            workspace_dir: std::env::temp_dir(),
            conversation_id: None,
            unattended: true,
            pinned_notes: Arc::new(Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: memory_store.clone(),
            task_store: task_store.clone(),
            commitment_store: commitment_store.clone(),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings.clone())),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });
        let deps = Arc::new(SchedulerDeps {
            settings: settings.clone(),
            task_store: task_store.clone(),
            commitment_store,
            run_ledger: run_ledger.clone(),
            heartbeat_store: Arc::new(HeartbeatStore::new(settings.clone())),
            memory_store,
            engine: Arc::new(ChatTurnEngine::new(reqwest::Client::new(), None)),
            registry: Arc::new(ToolRegistry::new(ctx, gestu_tools::all_builtin_tools())),
            pro: Arc::new(ProManager::new(
                settings,
                ProKeyProvisioner::new(reqwest::Client::new()),
            )),
            dispatch_callback: callback,
            webhook_port_file: None,
        });
        (deps, task_store, run_ledger)
    }

    fn sample_task(
        task_store: &TaskStore,
        project_id: Option<&str>,
        safety_preset: Option<&str>,
    ) -> ScheduledTask {
        let _ = task_store.add_task_if_absent(
            "Nightly tidy",
            "tidy the repo",
            1000,
            None,
            TaskTrigger::Time,
            |_| false,
        );
        // add_task_if_absent always creates unbound tasks; bind by
        // mutating the in-hand copy (execute_scheduled_task reads the
        // passed task, not a re-read).
        let mut task = task_store.list_tasks().remove(0);
        task.project_id = project_id.map(str::to_string);
        task.safety_preset = safety_preset.map(str::to_string);
        task
    }

    fn recording_callback(calls: CallLog, result: Result<String, String>) -> ScheduledDispatchFn {
        Arc::new(move |project_id, prompt, preset_id, title| {
            let calls = calls.clone();
            let result = result.clone();
            Box::pin(async move {
                calls
                    .lock()
                    .expect("calls lock")
                    .push((project_id, prompt, preset_id, title));
                result
            })
        })
    }

    #[tokio::test]
    async fn bound_task_dispatches_via_callback_and_ledgers_success() {
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let (deps, task_store, ledger) = test_deps(Some(recording_callback(
            calls.clone(),
            Ok("dispatch-42".into()),
        )));
        let task = sample_task(&task_store, Some("proj-1"), Some("safe"));

        execute_scheduled_task(&deps, &task).await;

        assert_eq!(
            calls.lock().unwrap().as_slice(),
            [(
                "proj-1".to_string(),
                "tidy the repo".to_string(),
                Some("safe".to_string()),
                "Nightly tidy".to_string(),
            )]
        );
        let records = ledger.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, Status::Ok);
        assert!(
            records[0].summary.contains("dispatch-42"),
            "ledger summary must mention dispatch id: {}",
            records[0].summary
        );
        assert_eq!(records[0].error_kind, None);
        let stored = &task_store.list_tasks()[0];
        assert!(stored.recent_executions[0].success);
        assert_eq!(stored.status, TaskStatus::Completed);
    }

    #[tokio::test]
    async fn bound_task_callback_error_ledgers_failure_without_legacy_run() {
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let (deps, task_store, ledger) = test_deps(Some(recording_callback(
            calls.clone(),
            Err("That project is no longer available.".into()),
        )));
        let task = sample_task(&task_store, Some("gone"), None);

        execute_scheduled_task(&deps, &task).await;

        assert_eq!(calls.lock().unwrap().len(), 1);
        let records = ledger.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, Status::Failed);
        assert_eq!(records[0].error_kind.as_deref(), Some("dispatch_error"));
        assert!(
            records[0]
                .summary
                .contains("That project is no longer available.")
        );
        // Legacy executor never ran: with no configured service it would
        // have failed the task with "No configured service" and written
        // NO ledger record at all.
        assert!(!records[0].summary.contains("No configured service"));
        let stored = &task_store.list_tasks()[0];
        assert!(!stored.recent_executions[0].success);
        assert_eq!(
            stored.status,
            TaskStatus::Completed,
            "failed dispatch needs review before repeating"
        );
    }

    #[tokio::test]
    async fn bound_task_without_callback_fails_closed() {
        let (deps, task_store, ledger) = test_deps(None);
        let task = sample_task(&task_store, Some("proj-1"), None);

        execute_scheduled_task(&deps, &task).await;

        let records = ledger.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, Status::Failed);
        assert_eq!(
            records[0].error_kind.as_deref(),
            Some("dispatch_unavailable")
        );
        assert!(records[0].summary.contains("failing closed"));
    }

    #[tokio::test]
    async fn unbound_task_never_calls_dispatch_callback() {
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let (deps, task_store, ledger) =
            test_deps(Some(recording_callback(calls.clone(), Ok("x".into()))));
        let task = sample_task(&task_store, None, None);

        execute_scheduled_task(&deps, &task).await;

        assert!(
            calls.lock().unwrap().is_empty(),
            "legacy path must not dispatch"
        );
        let rows = ledger.records();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].error_kind.as_deref(), Some("no_service"));
        assert_eq!(rows[0].status, RunStatus::Failed);
        let stored = &task_store.list_tasks()[0];
        assert_eq!(stored.last_result.as_deref(), Some("No configured service"));
    }

    async fn raw_http_request(port: u16, request: &[u8]) -> (u16, String) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let _ = stream.write_all(request).await;
        let mut resp = Vec::new();
        let _ = stream.read_to_end(&mut resp).await;
        let text = String::from_utf8_lossy(&resp).into_owned();
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .expect("status line");
        let body = text
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .to_string();
        (status, body)
    }

    fn trigger_request(path: &str, body: &str) -> Vec<u8> {
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn webhook_trigger_ok_wrong_token_bad_json_and_oversize() {
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let dir = std::env::temp_dir().join(format!("gestu-webhook-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let port_file = dir.join(WEBHOOK_PORT_FILENAME);
        let (_tx, rx) = watch::channel(false);
        // Real settings-backed ledger, mirroring `test_deps` above.
        let ledger = Arc::new(RunLedgerStore::new(AppSettings::new(Arc::new(
            InMemorySettings::new(),
        ))));
        let handle = spawn_webhook_listener(
            recording_callback(calls.clone(), Ok("dispatch-99".into())),
            Some(ledger.clone()),
            Some(port_file.clone()),
            rx,
        )
        .await
        .expect("webhook binds");

        // Port file mirrors debug.port: PORT=<n>\nTOKEN=<hex>\n
        let written = std::fs::read_to_string(&port_file).expect("port file");
        assert_eq!(
            written,
            format!("PORT={}\nTOKEN={}\n", handle.port, handle.token)
        );
        assert_eq!(handle.token.len(), 64, "32 random bytes hex-encoded");

        let ok_body = r#"{"project_id":"p1","prompt":"hi there","title":"T","preset":"safe"}"#;
        let (status, body) = raw_http_request(
            handle.port,
            &trigger_request(&format!("/trigger/{}", handle.token), ok_body),
        )
        .await;
        assert_eq!(status, 202);
        assert_eq!(body, r#"{"task_id":"dispatch-99"}"#);
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            [(
                "p1".to_string(),
                "hi there".to_string(),
                Some("safe".to_string()),
                "T".to_string(),
            )]
        );

        // Accepted webhook dispatch left a Manual ledger trail,
        // mirroring the scheduled path's acceptance-time record.
        let records = ledger.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, RunKind::Manual);
        assert_eq!(records[0].status, Status::Ok);
        assert_eq!(records[0].task_id.as_deref(), Some("dispatch-99"));
        assert_eq!(records[0].task_description, "T");
        assert!(
            records[0].summary.contains("dispatch-99"),
            "ledger summary must mention dispatch id: {}",
            records[0].summary
        );
        assert_eq!(records[0].error_kind, None);
        assert!(records[0].ended_at_epoch_ms >= records[0].started_at_epoch_ms);

        // Wrong token -> 404, callback untouched.
        let (status, _) = raw_http_request(
            handle.port,
            &trigger_request("/trigger/wrong-token", ok_body),
        )
        .await;
        assert_eq!(status, 404);
        assert_eq!(calls.lock().unwrap().len(), 1);

        // Other path -> 404.
        let (status, _) = raw_http_request(handle.port, &trigger_request("/nope", ok_body)).await;
        assert_eq!(status, 404);

        // Bad JSON -> 400.
        let (status, body) = raw_http_request(
            handle.port,
            &trigger_request(&format!("/trigger/{}", handle.token), "{not json"),
        )
        .await;
        assert_eq!(status, 400);
        assert!(body.contains("error"), "got {body}");

        // Missing required fields -> 400.
        let (status, _) = raw_http_request(
            handle.port,
            &trigger_request(
                &format!("/trigger/{}", handle.token),
                r#"{"project_id":"p1"}"#,
            ),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(calls.lock().unwrap().len(), 1);

        // Oversize (>64 KiB) -> 400.
        let big_prompt = "x".repeat(70 * 1024);
        let big_body = format!(r#"{{"project_id":"p1","prompt":"{big_prompt}"}}"#);
        let (status, body) = raw_http_request(
            handle.port,
            &trigger_request(&format!("/trigger/{}", handle.token), &big_body),
        )
        .await;
        assert_eq!(status, 400, "oversize must be 400, got {status} {body}");
        assert!(body.contains("too large"), "got {body}");

        // Pre-dispatch rejects above (wrong token/path, bad JSON,
        // missing fields, oversize) wrote no ledger records.
        assert_eq!(ledger.records().len(), 1);

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn webhook_failed_dispatch_ledgers_failure_and_keeps_400() {
        let ledger = Arc::new(RunLedgerStore::new(AppSettings::new(Arc::new(
            InMemorySettings::new(),
        ))));
        let calls: CallLog = Arc::new(Mutex::new(Vec::new()));
        let body = r#"{"project_id":"gone","prompt":"hi","title":"T"}"#;
        let (status, resp) = route_webhook_trigger(
            "POST",
            "/trigger/tok",
            body.as_bytes(),
            "tok",
            Some(recording_callback(
                calls,
                Err("That project is no longer available.".into()),
            )),
            Some(&ledger),
        )
        .await;
        assert_eq!(status, 400);
        assert!(
            resp.contains("That project is no longer available."),
            "got {resp}"
        );
        let records = ledger.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, RunKind::Manual);
        assert_eq!(records[0].status, Status::Failed);
        assert_eq!(records[0].error_kind.as_deref(), Some("dispatch_error"));
        assert_eq!(records[0].task_id, None);
        assert_eq!(records[0].task_description, "T");
        assert!(
            records[0]
                .summary
                .contains("That project is no longer available.")
        );
    }

    #[test]
    fn unattended_prompt_enables_dynamic_ui_for_chat_and_explicit_ui_requests_and_detects_local() {
        let (deps, _, _) = test_deps(None);
        let remote = ProviderCandidate {
            instance_id: "openai".into(),
            service: service_by_id("openai"),
            credentials: ServiceCredentials {
                api_key: "sk-test".into(),
                model_id: "gpt-4o".into(),
                base_url: String::new(),
                thinking_effort: "medium".into(),
                is_managed_route: false,
                is_free_managed_route: false,
            },
            fallback_display_name: None,
        };
        let on_device = ProviderCandidate {
            instance_id: "litert".into(),
            service: service_by_id("litert"),
            credentials: ServiceCredentials {
                api_key: String::new(),
                model_id: "local-gguf".into(),
                base_url: String::new(),
                thinking_effort: "none".into(),
                is_managed_route: false,
                is_free_managed_route: false,
            },
            fallback_display_name: None,
        };
        let loopback = ProviderCandidate {
            instance_id: "ollama".into(),
            service: service_by_id("openai-compatible"),
            credentials: ServiceCredentials {
                api_key: String::new(),
                model_id: "qwen2.5".into(),
                base_url: "http://127.0.0.1:11434/v1".into(),
                thinking_effort: "none".into(),
                is_managed_route: false,
                is_free_managed_route: false,
            },
            fallback_display_name: None,
        };

        // Heartbeat targeting chat enables Dynamic UI on remote models.
        let hb_chat =
            build_unattended_system_prompt(&deps, &remote, true, Some("Morning briefing"));
        assert!(hb_chat.contains("## Dynamic UI"));
        assert!(hb_chat.contains("```gestu-ui"));

        // Plain non-chat scheduled task omits all Gestu-UI instructions.
        let plain_sched =
            build_unattended_system_prompt(&deps, &remote, false, Some("Check disk space"));
        assert!(!plain_sched.contains("## Dynamic UI"));
        assert!(!plain_sched.contains("gestu-ui"));
        assert!(!plain_sched.contains("gestu-widget"));

        // Non-chat scheduled prompt explicitly requesting Gestu-UI enables Dynamic UI.
        let ui_sched = build_unattended_system_prompt(
            &deps,
            &remote,
            false,
            Some("Check inbox and present information with Gestu-UI"),
        );
        assert!(ui_sched.contains("## Dynamic UI"));

        // On-device model uses compact ChatLocal UI section when targeting chat.
        let local_hb = build_unattended_system_prompt(&deps, &on_device, true, Some("Heartbeat"));
        assert!(local_hb.contains("## Interactive UI & Widgets"));
        assert!(!local_hb.contains("## Dynamic UI\n"));

        // Loopback OpenAI-compatible model uses ChatLocal without UI when not targeting chat.
        let local_sched =
            build_unattended_system_prompt(&deps, &loopback, false, Some("Check build status"));
        assert!(local_sched.contains("Only call `web_search` or `web_fetch`"));
        assert!(!local_sched.contains("gestu-ui"));
        assert!(!local_sched.contains("gestu-widget"));
    }
}
