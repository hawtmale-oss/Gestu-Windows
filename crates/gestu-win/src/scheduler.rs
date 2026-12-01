use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, Timelike, Utc};
use gestu_llm::catalog::service_by_id;
use gestu_llm::engine::{ChatTurnEngine, ProviderCandidate, TurnParams};
use gestu_llm::prompt::{
    ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant, build_chat_system_prompt,
};
use gestu_llm::pro::ProManager;
use gestu_llm::stream::{ServiceCredentials, ThinkingDepth};
use gestu_storage::models::{
    ChatMessage, ChatRole, HeartbeatLogEntry, MessagePart, RunKind, RunRecord, RunStatus,
    ScheduledTask,
};
use gestu_storage::settings::AppSettings;
use gestu_storage::{CommitmentStore, HeartbeatStore, MemoryStore, RunLedgerStore, TaskStore};
use gestu_tools::registry::ToolRegistry;
use tokio::sync::watch;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::tray::show_windows_toast;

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

/// Runs due scheduled tasks (`TaskStore`), periodic heartbeats (`HeartbeatStore`), and overdue
/// commitment notifications (`CommitmentStore`) until `shutdown` flips true.
pub fn spawn_scheduler(deps: Arc<SchedulerDeps>, mut shutdown: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut rev_rx = deps.task_store.subscribe_revisions();
        loop {
            if *shutdown.borrow() {
                break;
            }
            let now_ms = Utc::now().timestamp_millis();

            // 1. Check overdue commitments
            for c in deps.commitment_store.due_unnotified(now_ms) {
                show_windows_toast("Gestu Reminder", &c.text);
                deps.commitment_store.mark_notified(&c.id, now_ms, true);
            }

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
                    execute_heartbeat(&deps).await;
                }
            }

            // Sleep until earliest wake deadline or task-revision change
            let next_wake = deps
                .task_store
                .next_wake_epoch_ms()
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

async fn execute_scheduled_task(deps: &SchedulerDeps, task: &ScheduledTask) {
    let start_ms = Utc::now().timestamp_millis();
    let candidates = build_unattended_candidates(deps);
    if candidates.is_empty() {
        deps.task_store
            .complete_task_run(&task.id, Utc::now().timestamp_millis(), false, "No configured service");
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
    let res = deps
        .engine
        .run_turn(
            TurnParams {
                candidates,
                history: vec![user_msg],
                system_prompt: Some(sys),
                request_timeout: Some(Duration::from_secs(120)),
                allow_tools: true,
            },
            Some(deps.registry.as_ref()),
            None,
            None,
        )
        .await;

    let end_ms = Utc::now().timestamp_millis();
    match res {
        Ok(msgs) => {
            let reply = msgs.last().map(|m| m.text()).unwrap_or_default();
            let preview: String = reply.chars().take(240).collect();
            deps.task_store.complete_task_run(&task.id, end_ms, true, &preview);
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
            deps.task_store.complete_task_run(&task.id, end_ms, false, &msg);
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

async fn execute_heartbeat(deps: &SchedulerDeps) {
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
        parts: vec![MessagePart::Text(hb_prompt)],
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
    let res = deps
        .engine
        .run_turn(
            TurnParams {
                candidates,
                history: vec![user_msg],
                system_prompt: Some(sys),
                request_timeout: Some(Duration::from_secs(120)),
                allow_tools: true,
            },
            Some(deps.registry.as_ref()),
            None,
            None,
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

fn build_unattended_candidates(deps: &SchedulerDeps) -> Vec<ProviderCandidate> {
    let mut out = Vec::new();
    for inst in deps.settings.configured_service_instances() {
        if !deps.settings.service_instance_enabled(&inst.instance_id) {
            continue;
        }
        let svc = service_by_id(&inst.service_id);
        if svc.is_on_device {
            continue;
        }
        let managed_url = deps.pro.managed_base_url_for_service(&svc);
        let api_key = if managed_url.is_some() {
            deps.pro.virtual_key()
        } else {
            deps.settings.instance_api_key(&inst.instance_id)
        };
        let model_id = deps
            .pro
            .managed_prompt_alias(&inst)
            .unwrap_or_else(|| deps.settings.instance_effective_model_id(&inst.instance_id));
        let base_url = managed_url.unwrap_or_else(|| deps.settings.instance_base_url(&inst.instance_id));
        out.push(ProviderCandidate {
            instance_id: inst.instance_id.clone(),
            service: svc,
            credentials: ServiceCredentials {
                api_key,
                model_id,
                base_url,
                thinking_effort: ThinkingDepth::High.wire_value().to_string(),
                is_managed_route: deps.pro.managed_base_url_for_service(&service_by_id(&inst.service_id)).is_some(),
                is_free_managed_route: false,
            },
            fallback_display_name: None,
        });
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
    })
}
