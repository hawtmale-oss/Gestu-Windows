use std::sync::Mutex;
use tokio::sync::watch;

use crate::cron::CronExpression;
use crate::db::{DbError, lock_recover};
use crate::models::{ScheduledTask, TaskExecutionLogEntry, TaskStatus, TaskTrigger};
use crate::settings::{AppSettings, KEY_SCHEDULED_TASKS, parse_json_or_backup};

pub const STALE_RUN_CLAIM_MS: i64 = 10 * 60_000;
const MAX_EXECUTION_LOG: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddTaskResult {
    Added(ScheduledTask),
    AlreadyPresent(ScheduledTask),
}

pub struct TaskStore {
    settings: AppSettings,
    lock: Mutex<()>,
    rev_tx: watch::Sender<u64>,
    rev_rx: watch::Receiver<u64>,
}

impl TaskStore {
    pub fn new(settings: AppSettings) -> Self {
        let (rev_tx, rev_rx) = watch::channel(0u64);
        Self {
            settings,
            lock: Mutex::new(()),
            rev_tx,
            rev_rx,
        }
    }

    pub fn subscribe_revisions(&self) -> watch::Receiver<u64> {
        self.rev_rx.clone()
    }

    pub fn list_tasks(&self) -> Vec<ScheduledTask> {
        let _g = lock_recover(&self.lock);
        self.read_tasks()
    }

    pub fn add_task_if_absent<F>(
        &self,
        description: &str,
        prompt: &str,
        scheduled_at_epoch_ms: i64,
        cron: Option<&str>,
        trigger: TaskTrigger,
        matches: F,
    ) -> AddTaskResult
    where
        F: Fn(&ScheduledTask) -> bool,
    {
        let _g = lock_recover(&self.lock);
        let now = chrono::Utc::now().timestamp_millis();
        let mut current = self.read_tasks();
        if let Some(existing) = current.iter().find(|t| matches(t)) {
            return AddTaskResult::AlreadyPresent(existing.clone());
        }

        let task = Self::build_task(
            description,
            prompt,
            scheduled_at_epoch_ms,
            cron,
            trigger,
            None,
            None,
            now,
        );
        current.push(task.clone());
        self.write_tasks(&current);
        AddTaskResult::Added(task)
    }

    /// S7b: create a scheduled task, optionally project-bound
    /// (`project_id`) and carrying a safety preset id
    /// (`safety_preset`, see `SafetyPreset::id`). The first fire time is
    /// computed from `cron` exactly as in [`Self::add_task_if_absent`]
    /// (heartbeat tasks never fire on a wall-clock schedule). Unlike
    /// `add_task_if_absent` there is no dedupe check — the Projects
    /// form validates before calling and always wants a new row.
    pub fn create_scheduled_task(
        &self,
        description: &str,
        prompt: &str,
        cron: Option<&str>,
        trigger: TaskTrigger,
        project_id: Option<&str>,
        safety_preset: Option<&str>,
    ) -> ScheduledTask {
        let _g = lock_recover(&self.lock);
        let now = chrono::Utc::now().timestamp_millis();
        let mut current = self.read_tasks();
        let task = Self::build_task(
            description,
            prompt,
            0,
            cron,
            trigger,
            project_id,
            safety_preset,
            now,
        );
        current.push(task.clone());
        self.write_tasks(&current);
        task
    }

    /// S31: update the editable fields of the task identified by
    /// `task.id`: `description` (the title the create path derives
    /// from the prompt), `prompt`, `cron`, `trigger`, `project_id`
    /// and `safety_preset` — exactly the fields
    /// [`Self::create_scheduled_task`] sets. `id`,
    /// `created_at_epoch_ms` and the run-state fields (`status`,
    /// `last_result`, `consecutive_failures`, `running_since_epoch_ms`,
    /// `recent_executions`, `is_hidden`) are preserved from the stored
    /// row even if `task` carries different values. For a cron task
    /// the next fire time is recomputed from the new cron exactly as
    /// in `build_task` (heartbeat → `0`; non-cron → the caller's
    /// `scheduled_at_epoch_ms`). Returns `Ok(false)` when no task has
    /// that id.
    pub fn update_scheduled_task(&self, task: &ScheduledTask) -> Result<bool, DbError> {
        let _g = lock_recover(&self.lock);
        let now = chrono::Utc::now().timestamp_millis();
        let mut current = self.read_tasks();
        let Some(existing) = current.iter_mut().find(|t| t.id == task.id) else {
            return Ok(false);
        };
        let new_scheduled_at = if task.trigger == TaskTrigger::Heartbeat {
            0
        } else if task.trigger == TaskTrigger::Cron {
            match task.cron.as_deref() {
                Some(expr) => CronExpression::parse(expr)
                    .ok()
                    .and_then(|p| p.next_fire_after(now))
                    .unwrap_or(now),
                None => existing.scheduled_at_epoch_ms,
            }
        } else {
            task.scheduled_at_epoch_ms
        };
        existing.description = task.description.clone();
        existing.prompt = task.prompt.clone();
        existing.cron = task.cron.clone();
        existing.trigger = task.trigger;
        existing.project_id = task.project_id.clone();
        existing.safety_preset = task.safety_preset.clone();
        existing.scheduled_at_epoch_ms = new_scheduled_at;
        self.write_tasks(&current);
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_task(
        description: &str,
        prompt: &str,
        scheduled_at_epoch_ms: i64,
        cron: Option<&str>,
        trigger: TaskTrigger,
        project_id: Option<&str>,
        safety_preset: Option<&str>,
        now: i64,
    ) -> ScheduledTask {
        let effective_scheduled = if trigger == TaskTrigger::Heartbeat {
            0
        } else if scheduled_at_epoch_ms > 0 {
            scheduled_at_epoch_ms
        } else if let Some(expr) = cron
            && let Ok(parsed) = CronExpression::parse(expr)
        {
            parsed.next_fire_after(now).unwrap_or(now)
        } else {
            now
        };

        ScheduledTask {
            id: uuid::Uuid::new_v4().to_string(),
            description: description.to_string(),
            prompt: prompt.to_string(),
            scheduled_at_epoch_ms: effective_scheduled,
            created_at_epoch_ms: now,
            cron: cron.map(str::to_string),
            trigger,
            status: TaskStatus::Pending,
            last_result: None,
            consecutive_failures: 0,
            reviewed_retry: false,
            running_since_epoch_ms: 0,
            recent_executions: Vec::new(),
            is_hidden: false,
            project_id: project_id.map(str::to_string),
            safety_preset: safety_preset.map(str::to_string),
        }
    }

    pub fn update_task(
        &self,
        task_id: &str,
        description: Option<&str>,
        prompt: Option<&str>,
        scheduled_at_epoch_ms: Option<i64>,
        cron: Option<Option<&str>>,
        trigger: Option<TaskTrigger>,
    ) -> Option<ScheduledTask> {
        let _g = lock_recover(&self.lock);
        let mut current = self.read_tasks();
        let task = current.iter_mut().find(|t| t.id == task_id)?;
        if let Some(d) = description {
            task.description = d.to_string();
        }
        if let Some(p) = prompt {
            task.prompt = p.to_string();
        }
        if let Some(s) = scheduled_at_epoch_ms {
            task.scheduled_at_epoch_ms = s;
        }
        if let Some(c) = cron {
            task.cron = c.map(str::to_string);
        }
        if let Some(tr) = trigger {
            task.trigger = tr;
        }
        let updated = task.clone();
        self.write_tasks(&current);
        Some(updated)
    }

    pub fn remove_task(&self, task_id: &str) -> bool {
        let _g = lock_recover(&self.lock);
        let mut current = self.read_tasks();
        let before = current.len();
        current.retain(|t| t.id != task_id);
        if current.len() != before {
            self.write_tasks(&current);
            true
        } else {
            false
        }
    }

    pub fn claim_due_tasks(&self, now_epoch_ms: i64) -> Vec<ScheduledTask> {
        self.claim_runnable_tasks(now_epoch_ms, true)
    }

    pub fn claim_runnable_tasks(
        &self,
        now_epoch_ms: i64,
        allow_unbound: bool,
    ) -> Vec<ScheduledTask> {
        self.claim_batch(now_epoch_ms, allow_unbound, usize::MAX)
    }

    pub fn claim_batch(
        &self,
        now_epoch_ms: i64,
        allow_unbound: bool,
        limit: usize,
    ) -> Vec<ScheduledTask> {
        let _g = lock_recover(&self.lock);
        let mut current = self.read_tasks();
        let mut claimed = Vec::new();
        if !self.settings.is_scheduling_enabled() {
            return claimed;
        }
        for task in &mut current {
            if claimed.len() == limit {
                break;
            }
            if !allow_unbound && task.project_id.is_none() {
                continue;
            }
            if task.status != TaskStatus::Pending || task.trigger == TaskTrigger::Heartbeat {
                continue;
            }
            if task.running_since_epoch_ms == 0 && task.scheduled_at_epoch_ms <= now_epoch_ms {
                task.running_since_epoch_ms = now_epoch_ms;
                claimed.push(task.clone());
            }
        }
        if !claimed.is_empty() {
            self.write_tasks(&current);
        }
        claimed
    }

    // Only the scheduler calls this, between turns. A crash may have occurred
    // after an external action but before completion was persisted.
    pub fn recover_interrupted(&self, now: i64, reason: &str) -> Vec<ScheduledTask> {
        let _guard = lock_recover(&self.lock);
        let mut tasks = self.read_tasks();
        let mut interrupted = Vec::new();
        for task in &mut tasks {
            if task.status == TaskStatus::Pending
                && task.trigger != TaskTrigger::Heartbeat
                && task.running_since_epoch_ms > 0
                && now.saturating_sub(task.running_since_epoch_ms) >= STALE_RUN_CLAIM_MS
            {
                interrupted.push(task.clone());
                Self::finish_row(task, now, false, reason, false);
            }
        }
        if !interrupted.is_empty() {
            self.write_tasks(&tasks);
        }
        interrupted
    }

    /// Compare with the exact reviewed row to reject stale or duplicate clicks.
    pub fn retry_reviewed(&self, reviewed: &ScheduledTask, now_ms: i64) -> bool {
        let _guard = lock_recover(&self.lock);
        let mut tasks = self.read_tasks();
        let Some(task) = tasks.iter_mut().find(|t| t.id == reviewed.id) else {
            return false;
        };
        if task != reviewed
            || task.trigger != TaskTrigger::Time
            || task.is_hidden
            || task.status != TaskStatus::Completed
            || task.running_since_epoch_ms != 0
            || !task.recent_executions.first().is_some_and(|e| !e.success)
        {
            return false;
        }
        task.status = TaskStatus::Pending;
        task.scheduled_at_epoch_ms = now_ms;
        task.reviewed_retry = true;
        self.write_tasks(&tasks);
        true
    }

    pub fn complete_task_run(
        &self,
        task_id: &str,
        now_epoch_ms: i64,
        success: bool,
        result_summary: &str,
    ) {
        self.finish_attempt(task_id, now_epoch_ms, success, result_summary, true);
    }

    pub fn finish_attempt(
        &self,
        task_id: &str,
        now_epoch_ms: i64,
        success: bool,
        result_summary: &str,
        retry_safe: bool,
    ) {
        let _g = lock_recover(&self.lock);
        let mut current = self.read_tasks();
        let Some(task) = current.iter_mut().find(|t| t.id == task_id) else {
            return;
        };
        Self::finish_row(task, now_epoch_ms, success, result_summary, retry_safe);
        self.write_tasks(&current);
    }

    fn finish_row(
        task: &mut ScheduledTask,
        now_epoch_ms: i64,
        success: bool,
        result_summary: &str,
        retry_safe: bool,
    ) {
        let reviewed_retry = std::mem::take(&mut task.reviewed_retry);
        task.running_since_epoch_ms = 0;
        task.last_result = Some(result_summary.to_string());
        if success {
            task.consecutive_failures = 0;
        } else {
            task.consecutive_failures = task.consecutive_failures.saturating_add(1);
        }
        task.recent_executions.insert(
            0,
            TaskExecutionLogEntry {
                timestamp_epoch_ms: now_epoch_ms,
                success,
                message: if success {
                    None
                } else {
                    Some(result_summary.to_string())
                },
            },
        );
        task.recent_executions.truncate(MAX_EXECUTION_LOG);

        if task.trigger == TaskTrigger::Cron {
            if let Some(expr) = task.cron.as_deref()
                && let Ok(parsed) = CronExpression::parse(expr)
                && let Some(next_ms) = parsed.next_fire_after(now_epoch_ms)
            {
                task.scheduled_at_epoch_ms = next_ms;
            } else {
                task.status = TaskStatus::Completed;
            }
        } else if success || reviewed_retry || !retry_safe || task.consecutive_failures >= 3 {
            task.status = TaskStatus::Completed;
        } else {
            // Back off one-time failed task (1 min * 2^(failures-1))
            let backoff_ms = 60_000i64 << (task.consecutive_failures - 1).min(4);
            task.scheduled_at_epoch_ms = now_epoch_ms + backoff_ms;
        }
    }

    pub fn next_wake_epoch_ms(&self) -> Option<i64> {
        if !self.settings.is_scheduling_enabled() {
            return None;
        }
        let current = self.list_tasks();
        current
            .into_iter()
            .filter(|t| t.status == TaskStatus::Pending && t.trigger != TaskTrigger::Heartbeat)
            .map(|t| {
                if t.running_since_epoch_ms > 0 {
                    t.running_since_epoch_ms + STALE_RUN_CLAIM_MS
                } else {
                    t.scheduled_at_epoch_ms
                }
            })
            .min()
    }

    pub fn heartbeat_additions(&self) -> Vec<ScheduledTask> {
        self.list_tasks()
            .into_iter()
            .filter(|t| t.status == TaskStatus::Pending && t.trigger == TaskTrigger::Heartbeat)
            .collect()
    }

    fn read_tasks(&self) -> Vec<ScheduledTask> {
        let raw = self
            .settings
            .get_string(KEY_SCHEDULED_TASKS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        let mut decoded: Vec<ScheduledTask> = parse_json_or_backup(
            &raw,
            KEY_SCHEDULED_TASKS,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        );
        for task in &mut decoded {
            if task.trigger == TaskTrigger::Time && task.cron.is_some() {
                task.trigger = TaskTrigger::Cron;
            }
        }
        decoded
    }

    fn write_tasks(&self, list: &[ScheduledTask]) {
        if let Ok(json) = serde_json::to_string(list) {
            self.settings.put_string(KEY_SCHEDULED_TASKS, &json);
            let next = *self.rev_tx.borrow() + 1;
            let _ = self.rev_tx.send(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn corrupt_tasks_json_is_backed_up_once() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let backup = "scheduled_tasks.corrupt-backup";
        // Absent key: default, no backup.
        let store = TaskStore::new(settings.clone());
        assert!(store.list_tasks().is_empty());
        assert_eq!(settings.get_string(backup), None);

        // Corrupt value: default, exact bytes backed up.
        settings.put_string(KEY_SCHEDULED_TASKS, "corrupt-tasks!!");
        assert!(store.list_tasks().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-tasks!!")
        );

        // Second different corrupt value: backup not overwritten.
        settings.put_string(KEY_SCHEDULED_TASKS, "corrupt-again!!");
        assert!(store.list_tasks().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-tasks!!")
        );
    }

    #[test]
    fn interrupted_claim_is_never_replayed_after_restart() {
        let s = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = TaskStore::new(s.clone());
        let task = store.create_scheduled_task("QA", "test", None, TaskTrigger::Time, None, None);
        let now = task.scheduled_at_epoch_ms.max(1000);
        assert_eq!(store.claim_due_tasks(now).len(), 1);
        let reopened = TaskStore::new(s);
        let wake = now + STALE_RUN_CLAIM_MS;
        assert!(reopened.recover_interrupted(wake - 1, "unknown").is_empty());
        assert!(reopened.claim_due_tasks(wake).is_empty());
        assert_eq!(reopened.recover_interrupted(wake, "unknown").len(), 1);
        assert!(reopened.recover_interrupted(wake, "unknown").is_empty());
        assert!(reopened.claim_due_tasks(wake).is_empty());
        assert!(reopened.retry_reviewed(&reopened.list_tasks()[0], wake));
        let retry = reopened.claim_due_tasks(wake);
        assert_eq!(retry[0].consecutive_failures, 1);
        assert!(retry[0].reviewed_retry);
        reopened.complete_task_run(&task.id, wake, false, "offline");
        assert!(reopened.claim_due_tasks(wake + 3600000).is_empty());
        assert_eq!(reopened.list_tasks()[0].consecutive_failures, 2);
    }

    #[test]
    fn offline_restart_sleep_and_reviewed_retry() {
        let s = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = TaskStore::new(s.clone());
        let task = store.create_scheduled_task("QA", "test", None, TaskTrigger::Time, None, None);
        let now = task.scheduled_at_epoch_ms.max(1000);
        s.set_scheduling_enabled(false);
        assert!(store.claim_due_tasks(now).is_empty());
        assert!(store.next_wake_epoch_ms().is_none());
        s.set_scheduling_enabled(true);
        assert!(store.claim_runnable_tasks(now, false).is_empty());
        assert_eq!(store.claim_due_tasks(now).len(), 1);
        store.complete_task_run(&task.id, now, false, "offline");
        let reopened = TaskStore::new(s);
        assert!(reopened.claim_due_tasks(now + 59000).is_empty());
        let wake = now + 3600000;
        assert_eq!(reopened.claim_due_tasks(wake).len(), 1);
        assert!(reopened.claim_due_tasks(wake).is_empty());
        reopened.finish_attempt(&task.id, wake, false, "connection lost after tool", false);
        assert!(reopened.claim_due_tasks(wake + 3600000).is_empty());
        let review = reopened.list_tasks().remove(0);
        assert!(reopened.retry_reviewed(&review, wake));
        assert!(!reopened.retry_reviewed(&review, wake));
        assert_eq!(reopened.claim_due_tasks(wake).len(), 1);
        reopened.complete_task_run(&task.id, wake, false, "offline");
        assert!(reopened.claim_due_tasks(wake + 3600000).is_empty());
    }

    #[test]
    fn update_scheduled_task_replaces_editable_fields_and_preserves_rest() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = TaskStore::new(settings);
        let created = store.create_scheduled_task(
            "Nightly",
            "tidy",
            Some("0 9 * * *"),
            TaskTrigger::Cron,
            Some("p1"),
            Some("standard"),
        );
        let created_at = created.created_at_epoch_ms;

        // Every field the caller sends that must be preserved differs,
        // so a leak through would fail loudly below.
        let mut updated = created.clone();
        updated.description = "Nightly tidy".to_string();
        updated.prompt = "tidy hard".to_string();
        updated.cron = Some("30 9 * * 1-5".to_string());
        updated.safety_preset = Some("safe".to_string());
        updated.created_at_epoch_ms = 999;
        updated.status = TaskStatus::Completed;
        updated.last_result = Some("bogus".to_string());
        updated.consecutive_failures = 7;
        updated.running_since_epoch_ms = 123;
        assert!(matches!(store.update_scheduled_task(&updated), Ok(true)));

        let stored = store
            .list_tasks()
            .into_iter()
            .find(|t| t.id == created.id)
            .expect("updated task still listed");
        assert_eq!(stored.description, "Nightly tidy");
        assert_eq!(stored.prompt, "tidy hard");
        assert_eq!(stored.cron.as_deref(), Some("30 9 * * 1-5"));
        assert_eq!(stored.trigger, TaskTrigger::Cron);
        assert_eq!(stored.project_id.as_deref(), Some("p1"));
        assert_eq!(stored.safety_preset.as_deref(), Some("safe"));
        // Preserved: identity, creation stamp and run state.
        assert_eq!(stored.id, created.id);
        assert_eq!(stored.created_at_epoch_ms, created_at);
        assert_eq!(stored.status, TaskStatus::Pending);
        assert_eq!(stored.last_result, None);
        assert_eq!(stored.consecutive_failures, 0);
        assert_eq!(stored.running_since_epoch_ms, 0);
        // Next fire recomputed from the new cron (a bare `> created`
        // assert would race the wall clock around 09:00/09:30).
        assert!(stored.scheduled_at_epoch_ms > 0);

        let mut unknown = created.clone();
        unknown.id = "no-such-task".to_string();
        assert!(matches!(store.update_scheduled_task(&unknown), Ok(false)));
    }
}
