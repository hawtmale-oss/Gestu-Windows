use std::sync::Mutex;

use crate::db::lock_recover;
use crate::models::{Commitment, CommitmentBasis, CommitmentStatus};
use crate::settings::{AppSettings, KEY_COMMITMENTS, parse_json_or_backup};

pub struct CommitmentStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl CommitmentStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn list(&self) -> Vec<Commitment> {
        let _g = lock_recover(&self.lock);
        self.read()
    }

    pub fn add(&self, text: &str, due_at_epoch_ms: i64, basis: CommitmentBasis) -> Commitment {
        let _g = lock_recover(&self.lock);
        let now = chrono::Utc::now().timestamp_millis();
        let mut all = self.read();
        let entry = Commitment {
            id: uuid::Uuid::new_v4().to_string(),
            text: text.trim().to_string(),
            due_at_epoch_ms,
            created_at_epoch_ms: now,
            updated_at_epoch_ms: now,
            basis,
            quote: text.trim().to_string(),
            status: CommitmentStatus::Open,
            notified_at_epoch_ms: None,
            last_delivery_attempt_at_epoch_ms: None,
            notification_delivered: false,
            resolved_at_epoch_ms: None,
            created_from_conversation_id: None,
            created_from_conversation_title: None,
            linked_task_id: None,
            in_schedule: false,
        };
        all.push(entry.clone());
        self.write(&all);
        entry
    }

    pub fn mark_done(&self, id: &str) -> bool {
        self.set_status(id, CommitmentStatus::Done, None)
    }

    /// Compare the approved row and apply the change under one store lock.
    pub fn mark_done_if_unchanged(&self, approved: &Commitment) -> bool {
        self.set_status(&approved.id, CommitmentStatus::Done, Some(approved))
    }

    pub fn cancel(&self, id: &str) -> bool {
        self.set_status(id, CommitmentStatus::Cancelled, None)
    }

    pub fn due_unnotified(&self, now_epoch_ms: i64) -> Vec<Commitment> {
        let _g = lock_recover(&self.lock);
        self.read()
            .into_iter()
            .filter(|c| {
                c.status == CommitmentStatus::Open
                    && c.notified_at_epoch_ms.is_none()
                    && c.due_at_epoch_ms <= now_epoch_ms
            })
            .collect()
    }

    pub fn mark_notified(&self, id: &str, now_epoch_ms: i64, delivered: bool) {
        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        if let Some(c) = all.iter_mut().find(|c| c.id == id) {
            c.last_delivery_attempt_at_epoch_ms = Some(now_epoch_ms);
            if delivered {
                c.notified_at_epoch_ms = Some(now_epoch_ms);
                c.notification_delivered = true;
            }
            c.updated_at_epoch_ms = now_epoch_ms;
            self.write(&all);
        }
    }

    fn set_status(
        &self,
        id: &str,
        status: CommitmentStatus,
        approved: Option<&Commitment>,
    ) -> bool {
        let _g = lock_recover(&self.lock);
        let now = chrono::Utc::now().timestamp_millis();
        let mut all = self.read();
        let mut matching = all.iter_mut().filter(|c| c.id == id);
        if let Some(c) = matching.next()
            && matching.next().is_none()
            && c.status == CommitmentStatus::Open
            && approved.is_none_or(|snapshot| snapshot == c)
        {
            c.status = status;
            c.resolved_at_epoch_ms = Some(now);
            c.updated_at_epoch_ms = now;
            self.write(&all);
            true
        } else {
            false
        }
    }

    fn read(&self) -> Vec<Commitment> {
        let raw = self
            .settings
            .get_string(KEY_COMMITMENTS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_COMMITMENTS,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write(&self, list: &[Commitment]) {
        if let Ok(json) = serde_json::to_string(list) {
            self.settings.put_string(KEY_COMMITMENTS, &json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn commitment_completion_rejects_stale_approval() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = CommitmentStore::new(settings);
        let approved = store.add("keep", 1, CommitmentBasis::UserRequest);
        let mut changed = approved.clone();
        changed.text = "changed".into();
        store.write(&[changed.clone()]);
        assert!(!store.mark_done_if_unchanged(&approved));
        assert_eq!(store.list(), [changed.clone()]);
        assert!(store.mark_done_if_unchanged(&changed));
        assert!(!store.mark_done_if_unchanged(&changed));
    }

    #[test]
    fn corrupt_commitments_json_is_backed_up_once() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let backup = "commitments.corrupt-backup";
        let store = CommitmentStore::new(settings.clone());
        // Absent key: default, no backup.
        assert!(store.list().is_empty());
        assert_eq!(settings.get_string(backup), None);

        // Corrupt value: default, exact bytes backed up.
        settings.put_string(KEY_COMMITMENTS, "corrupt-commitments!!");
        assert!(store.list().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-commitments!!")
        );

        // Second different corrupt value: backup not overwritten.
        settings.put_string(KEY_COMMITMENTS, "corrupt-again!!");
        assert!(store.list().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-commitments!!")
        );
    }
}
