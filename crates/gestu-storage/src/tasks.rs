use std::sync::Mutex;
use tokio::sync::watch;

use crate::cron::CronExpression;
use crate::db::lock_recover;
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
        let _g = lock_recover(&self.lock);
        let mut current = self.read_tasks();
        let mut claimed = Vec::new();
        for task in &mut current {
            if task.status != TaskStatus::Pending || task.trigger == TaskTrigger::Heartbeat {
                continue;
            }
            let claim_expired = task.running_since_epoch_ms == 0
                || now_epoch_ms - task.running_since_epoch_ms >= STALE_RUN_CLAIM_MS;
            if claim_expired && task.scheduled_at_epoch_ms <= now_epoch_ms {
                task.running_since_epoch_ms = now_epoch_ms;
                claimed.push(task.clone());
            }
        }
        if !claimed.is_empty() {
            self.write_tasks(&current);
        }
        claimed
    }

    pub fn complete_task_run(
        &self,
        task_id: &str,
        now_epoch_ms: i64,
        success: bool,
        result_summary: &str,
    ) {
        let _g = lock_recover(&self.lock);
        let mut current = self.read_tasks();
        let Some(task) = current.iter_mut().find(|t| t.id == task_id) else {
            return;
        };
        task.running_since_epoch_ms = 0;
        task.last_result = Some(result_summary.to_string());
        if success {
            task.consecutive_failures = 0;
        } else {
            task.consecutive_failures += 1;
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
        } else if success || task.consecutive_failures >= 3 {
            task.status = TaskStatus::Completed;
        } else {
            // Back off one-time failed task (1 min * 2^(failures-1))
            let backoff_ms = 60_000i64 << (task.consecutive_failures - 1).min(4);
            task.scheduled_at_epoch_ms = now_epoch_ms + backoff_ms;
        }

        self.write_tasks(&current);
    }

    pub fn next_wake_epoch_ms(&self) -> Option<i64> {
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
}
