use std::sync::Mutex;

use crate::models::{Commitment, CommitmentBasis, CommitmentStatus};
use crate::settings::{AppSettings, KEY_COMMITMENTS};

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
        let _g = self.lock.lock().expect("commitment lock poisoned");
        self.read()
    }

    pub fn add(&self, text: &str, due_at_epoch_ms: i64, basis: CommitmentBasis) -> Commitment {
        let _g = self.lock.lock().expect("commitment lock poisoned");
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
        self.set_status(id, CommitmentStatus::Done)
    }

    pub fn cancel(&self, id: &str) -> bool {
        self.set_status(id, CommitmentStatus::Cancelled)
    }

    pub fn due_unnotified(&self, now_epoch_ms: i64) -> Vec<Commitment> {
        let _g = self.lock.lock().expect("commitment lock poisoned");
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
        let _g = self.lock.lock().expect("commitment lock poisoned");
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

    fn set_status(&self, id: &str, status: CommitmentStatus) -> bool {
        let _g = self.lock.lock().expect("commitment lock poisoned");
        let now = chrono::Utc::now().timestamp_millis();
        let mut all = self.read();
        if let Some(c) = all.iter_mut().find(|c| c.id == id && c.status == CommitmentStatus::Open) {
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
        let raw = self.settings.get_string(KEY_COMMITMENTS).unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn write(&self, list: &[Commitment]) {
        if let Ok(json) = serde_json::to_string(list) {
            self.settings.put_string(KEY_COMMITMENTS, &json);
        }
    }
}
