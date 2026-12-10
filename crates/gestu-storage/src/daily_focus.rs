use std::sync::Mutex;

use chrono::{Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::db::lock_recover;
use crate::settings::{AppSettings, KEY_DAILY_FOCUS_ITEMS, parse_json_or_backup};

/// Maximum length of a focus item's text in Unicode scalar values, measured after trimming.
pub const MAX_DAILY_FOCUS_TEXT_LEN: usize = 180;

/// Maximum number of simultaneously unfinished (open) focus items; completed items do not count.
pub const MAX_UNFINISHED_DAILY_FOCUS: usize = 50;

/// One checklist item in the user's daily focus list (ports Android `DailyFocusStore.kt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyFocusItem {
    pub id: String,
    pub text: String,
    #[serde(default, alias = "isCompleted")]
    pub completed: bool,
    #[serde(alias = "createdAtEpochMs")]
    pub created_at_ms: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "completedAtEpochMs"
    )]
    pub completed_at_ms: Option<i64>,
}

/// Validation errors returned by [`DailyFocusStore`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DailyFocusError {
    #[error("Focus item text cannot be blank")]
    BlankText,

    #[error("Focus item text exceeds maximum length of {max} characters (got {actual})")]
    TextTooLong { max: usize, actual: usize },

    #[error("Cannot have more than {max} unfinished focus items")]
    UnfinishedLimitReached { max: usize },
}

/// Persisted daily focus checklist stored in [`AppSettings`] under [`KEY_DAILY_FOCUS_ITEMS`].
///
/// Mirrors Android `DailyFocusStore.kt`:
/// - Trims input text and rejects blank or >180-character entries.
/// - Caps open (unfinished) items at 50; completed items do not count toward the cap,
///   and re-opening a completed item enforces the same 50-open cap.
/// - Never auto-resets items at midnight.
pub struct DailyFocusStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl DailyFocusStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    /// Returns all focus items in insertion order (never auto-resets at midnight).
    pub fn list_all(&self) -> Vec<DailyFocusItem> {
        let _g = lock_recover(&self.lock);
        self.read()
    }

    /// Returns unfinished (open) focus items in insertion order.
    pub fn open_items(&self) -> Vec<DailyFocusItem> {
        let _g = lock_recover(&self.lock);
        self.read().into_iter().filter(|i| !i.completed).collect()
    }

    /// Returns items completed on `local_date_ymd` (formatted `"YYYY-MM-DD"` in local time),
    /// sorted newest-first by `completed_at_ms` (tie-breaking by `created_at_ms` descending).
    pub fn completed_today(&self, local_date_ymd: &str) -> Vec<DailyFocusItem> {
        let target = local_date_ymd.trim();
        if target.is_empty() {
            return Vec::new();
        }
        let _g = lock_recover(&self.lock);
        let mut matched: Vec<DailyFocusItem> = self
            .read()
            .into_iter()
            .filter(|item| {
                if !item.completed {
                    return false;
                }
                let Some(ts) = item.completed_at_ms else {
                    return false;
                };
                Local
                    .timestamp_millis_opt(ts)
                    .single()
                    .is_some_and(|dt| dt.format("%Y-%m-%d").to_string() == target)
            })
            .collect();
        matched.sort_by(|a, b| {
            b.completed_at_ms
                .unwrap_or(0)
                .cmp(&a.completed_at_ms.unwrap_or(0))
                .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
        });
        matched
    }

    /// Trims and appends a new focus item using the current UTC timestamp.
    pub fn add(&self, text: &str) -> Result<DailyFocusItem, DailyFocusError> {
        self.add_at(text, Utc::now().timestamp_millis())
    }

    /// Trims and appends a new focus item with an explicit timestamp (useful for deterministic tests).
    pub fn add_at(&self, text: &str, now_ms: i64) -> Result<DailyFocusItem, DailyFocusError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(DailyFocusError::BlankText);
        }
        let char_len = trimmed.chars().count();
        if char_len > MAX_DAILY_FOCUS_TEXT_LEN {
            return Err(DailyFocusError::TextTooLong {
                max: MAX_DAILY_FOCUS_TEXT_LEN,
                actual: char_len,
            });
        }

        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        let open_count = all.iter().filter(|i| !i.completed).count();
        if open_count >= MAX_UNFINISHED_DAILY_FOCUS {
            return Err(DailyFocusError::UnfinishedLimitReached {
                max: MAX_UNFINISHED_DAILY_FOCUS,
            });
        }

        let item = DailyFocusItem {
            id: Uuid::new_v4().to_string(),
            text: trimmed.to_string(),
            completed: false,
            created_at_ms: now_ms,
            completed_at_ms: None,
        };
        all.push(item.clone());
        self.write(&all);
        Ok(item)
    }

    /// Toggles the completion state of the item with `id` using the current UTC timestamp.
    ///
    /// Re-opening a completed item enforces the [`MAX_UNFINISHED_DAILY_FOCUS`] open-item cap.
    /// Unknown IDs return `Ok(None)`.
    pub fn toggle(&self, id: &str) -> Result<Option<DailyFocusItem>, DailyFocusError> {
        self.toggle_at(id, Utc::now().timestamp_millis())
    }

    /// Toggles the completion state of the item with `id` using an explicit timestamp.
    pub fn toggle_at(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<Option<DailyFocusItem>, DailyFocusError> {
        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        let Some(idx) = all.iter().position(|i| i.id == id) else {
            return Ok(None);
        };
        let next_completed = !all[idx].completed;
        if !next_completed {
            let open_count = all.iter().filter(|i| !i.completed).count();
            if open_count >= MAX_UNFINISHED_DAILY_FOCUS {
                return Err(DailyFocusError::UnfinishedLimitReached {
                    max: MAX_UNFINISHED_DAILY_FOCUS,
                });
            }
        }
        all[idx].completed = next_completed;
        all[idx].completed_at_ms = if next_completed { Some(now_ms) } else { None };
        let updated = all[idx].clone();
        self.write(&all);
        Ok(Some(updated))
    }

    /// Removes the item with `id`. Returns `true` if an item was removed.
    pub fn remove(&self, id: &str) -> bool {
        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        let before = all.len();
        all.retain(|i| i.id != id);
        if all.len() != before {
            self.write(&all);
            true
        } else {
            false
        }
    }

    /// Removes all completed items and returns how many were cleared.
    pub fn clear_completed(&self) -> usize {
        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        let before = all.len();
        all.retain(|i| !i.completed);
        let removed = before - all.len();
        if removed > 0 {
            self.write(&all);
        }
        removed
    }

    fn read(&self) -> Vec<DailyFocusItem> {
        let raw = self
            .settings
            .get_string(KEY_DAILY_FOCUS_ITEMS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_DAILY_FOCUS_ITEMS,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write(&self, items: &[DailyFocusItem]) {
        if let Ok(json) = serde_json::to_string(items) {
            self.settings.put_string(KEY_DAILY_FOCUS_ITEMS, &json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn corrupt_daily_focus_json_is_backed_up_once() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let backup = "daily_focus_items.corrupt-backup";
        let store = DailyFocusStore::new(settings.clone());
        // Absent key: default, no backup.
        assert!(store.list_all().is_empty());
        assert_eq!(settings.get_string(backup), None);

        // Corrupt value: default, exact bytes backed up.
        settings.put_string(KEY_DAILY_FOCUS_ITEMS, "corrupt-daily-focus!!");
        assert!(store.list_all().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-daily-focus!!")
        );

        // Second different corrupt value: backup not overwritten.
        settings.put_string(KEY_DAILY_FOCUS_ITEMS, "corrupt-again!!");
        assert!(store.list_all().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-daily-focus!!")
        );
    }
}
