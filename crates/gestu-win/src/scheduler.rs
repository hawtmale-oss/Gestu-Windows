use std::future::Future;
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
use serde_json::json;
use tokio::sync::watch;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::tray::show_windows_toast;

pub const HEARTBEAT_CONVERSATION_ID: &str = "gestu-heartbeat-thread";
const MAX_HEARTBEAT_MESSAGES: usize = 100;

/// Optional callback invoked whenever an overdue unnotified commitment fires in the scheduler.
pub type CommitmentNotifyFn = Arc<dyn Fn(&Commitment) + Send + Sync>;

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
}

/// Safe unattended `ToolExecutor` policy wrapper for scheduled tasks and heartbeats.
/// Blocks destructive/world tools (shell, desktop control, file delete/write/move/edit,
/// email send/delete, URL launching, task cancellation, soul mutation, and confirmation-gated MCP
/// tools) unless `full_access_mode` or (`root_access_enabled` && `unattended_root_allowed`) is on.
pub struct UnattendedToolPolicy<E: ToolExecutor + ?Sized> {
    inner: Arc<E>,
    settings: AppSettings,
}

impl<E: ToolExecutor + ?Sized> UnattendedToolPolicy<E> {
    pub fn new(inner: Arc<E>, settings: AppSettings) -> Self {
        Self { inner, settings }
    }

    pub fn is_elevated_unattended_allowed(&self) -> bool {
        self.settings.is_full_access_mode()
            || (self.settings.is_root_access_enabled()
                && self.settings.is_unattended_root_allowed())
    }

    pub fn is_tool_allowed(&self, tool_name: &str) -> bool {
        if self.is_elevated_unattended_allowed() {
            return true;
        }
        let canonical = resolve_tool_alias(tool_name);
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
        "send_notification" | "schedule_task" | "create_commitment" | "complete_commitment"
    )
}

fn is_unattended_blocked_tool(canonical_name: &str) -> bool {
    canonical_name.starts_with("desktop_")
        || matches!(
            canonical_name,
            "execute_shell_command"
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
        self.inner
            .tool_schemas()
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
                            "Blocked by unattended ToolPolicy: '{}' is a destructive/world tool and requires full_access_mode or unattended root allowance.",
                            call.name
                        )
                    })
                    .to_string(),
                    succeeded: false,
                    duration_ms: 0,
                };
            }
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
            let due_tasks = deps.task_store.claim_due_tasks(now_ms);
            for task in due_tasks {
                execute_scheduled_task(&deps, &task).await;
            }

            // 3. Check periodic heartbeat
            let hb_cfg = deps.heartbeat_store.config();
            if hb_cfg.enabled {
                let local_hour = Local::now().hour() as i32;
                let in_active_hours = if hb_cfg.active_hours_start <= hb_cfg.active_hours_end {
                    local_hour >= hb_cfg.active_hours_start && local_hour < hb_cfg.active_hours_end
                } else {
                    local_hour >= hb_cfg.active_hours_start || local_hour < hb_cfg.active_hours_end
                };
                let interval_ms = (hb_cfg.interval_minutes.max(15) as i64) * 60_000;
                if in_active_hours && now_ms - hb_cfg.last_heartbeat_attempt_epoch_ms >= interval_ms
                {
                    execute_heartbeat(&deps, conversations_db.as_deref()).await;
                }
            }

            // Sleep until earliest task or commitment wake deadline, or task-revision change
            let task_wake = deps.task_store.next_wake_epoch_ms();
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
    let candidates = build_unattended_candidates(deps);
    if candidates.is_empty() {
        let reason = if deps.settings.total_privacy_mode() {
            "No local/loopback service available under Total Privacy Mode"
        } else {
            "No configured service"
        };
        deps.task_store
            .complete_task_run(&task.id, Utc::now().timestamp_millis(), false, reason);
        return;
    }

    let prompt_text = format!(
        "[Scheduled Task: {}]\n{}",
        task.description, task.prompt
    );
    let user_msg = ChatMessage {
        id: Uuid::new_v4().to_string(),
        role: ChatRole::User,
        parts: vec![MessagePart::Text(prompt_text)],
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

    let sys = build_unattended_system_prompt(deps, &candidates[0]);
    let policy = UnattendedToolPolicy::new(deps.registry.clone(), deps.settings.clone());
    let options = TurnOptions {
        total_privacy: Some(deps.settings.total_privacy_mode()),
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
                tool_call_count: 0,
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
            deps.task_store
                .complete_task_run(&task.id, end_ms, false, &msg);
            deps.run_ledger.append(RunRecord {
                id: Uuid::new_v4().to_string(),
                task_id: Some(task.id.clone()),
                task_description: task.description.clone(),
                kind: RunKind::Scheduled,
                started_at_epoch_ms: start_ms,
                ended_at_epoch_ms: end_ms,
                status: RunStatus::Failed,
                summary: msg,
                tool_call_count: 0,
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
        return;
    }

    let hb_prompt = deps.heartbeat_store.prompt();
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

    let sys = build_unattended_system_prompt(deps, &candidates[0]);
    let policy = UnattendedToolPolicy::new(deps.registry.clone(), deps.settings.clone());
    let options = TurnOptions {
        total_privacy: Some(deps.settings.total_privacy_mode()),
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
                tool_call_count: 0,
                input_tokens: None,
                output_tokens: None,
                error_kind: None,
                notification_delivered: false,
            });
        }
        Err(err) => {
            cfg.consecutive_failures += 1;
            deps.heartbeat_store.set_config(&cfg);
            deps.heartbeat_store.append_log(HeartbeatLogEntry {
                timestamp_epoch_ms: end_ms,
                success: false,
                error: Some(err.to_string()),
            });
        }
    }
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
        if !settings.service_instance_enabled(&inst.instance_id) {
            continue;
        }
        let svc = service_by_id(&inst.service_id);
        let managed_url = if total_privacy {
            None
        } else {
            pro.managed_base_url_for_service(&svc)
        };
        let api_key = if managed_url.is_some() {
            pro.virtual_key()
        } else {
            settings.instance_api_key(&inst.instance_id)
        };
        let model_id = if managed_url.is_some() {
            pro.managed_prompt_alias(&inst)
                .unwrap_or_else(|| settings.instance_effective_model_id(&inst.instance_id))
        } else {
            settings.instance_effective_model_id(&inst.instance_id)
        };
        let base_url = managed_url
            .clone()
            .unwrap_or_else(|| settings.instance_base_url(&inst.instance_id));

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

fn build_unattended_system_prompt(deps: &SchedulerDeps, active: &ProviderCandidate) -> String {
    let all_mem = deps.memory_store.get_all_memories();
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
    let (cat, loaded) = deps.registry.catalog_sections();
    let rt = ChatPromptRuntimeContext {
        platform: "Windows".into(),
        model_id: active.credentials.model_id.clone(),
        provider_name: active.service.display_name.to_string(),
    };
    build_chat_system_prompt(&ChatSystemPromptParams {
        variant: Some(SystemPromptVariant::ChatRemote),
        soul: &deps.settings.soul_text(),
        has_tools: true,
        memory_enabled: deps.settings.is_memory_enabled(),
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
        dynamic_ui: false,
        vector_art: false,
        ..Default::default()
    })
}
