use std::sync::Mutex;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::lock_recover;
use crate::settings::{AppSettings, KEY_SAVED_INTERACTIVE_APPS, parse_json_or_backup};

/// Maximum number of saved interactive apps retained (newest-first).
pub const MAX_SAVED_INTERACTIVE_APPS: usize = 30;

fn default_category() -> String {
    "App".to_string()
}

/// One saved interactive `gestu-ui` app or `gestu-widget` HTML app (ports Android `SavedAppsStorage.kt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedInteractiveApp {
    pub id: String,
    pub title: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub node_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget_html: Option<String>,
    #[serde(default, alias = "timestamp")]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Persisted library of user-saved interactive apps stored in [`AppSettings`] under
/// [`KEY_SAVED_INTERACTIVE_APPS`] (capped at [`MAX_SAVED_INTERACTIVE_APPS`], newest-first).
pub struct SavedAppsStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl SavedAppsStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    /// Returns all saved apps in newest-first order.
    pub fn list(&self) -> Vec<SavedInteractiveApp> {
        let _g = lock_recover(&self.lock);
        self.read()
    }

    /// Looks up a saved app by `id`.
    pub fn get(&self, id: &str) -> Option<SavedInteractiveApp> {
        let _g = lock_recover(&self.lock);
        self.read().into_iter().find(|a| a.id == id)
    }

    /// Inserts a new app or updates an existing app with the same `id`, moving it to the front
    /// (newest-first) and enforcing the 30-item cap by dropping the oldest entries.
    pub fn save_or_update(&self, mut app: SavedInteractiveApp) -> SavedInteractiveApp {
        let _g = lock_recover(&self.lock);
        let now = Utc::now().timestamp_millis();

        app.id = app.id.trim().to_string();
        if app.id.is_empty() {
            let short = &Uuid::new_v4().simple().to_string()[..12];
            app.id = format!("app_{short}");
        }
        let trimmed_title = app.title.trim();
        app.title = if trimmed_title.is_empty() {
            "Interactive App".to_string()
        } else {
            trimmed_title.to_string()
        };
        let trimmed_cat = app.category.trim();
        app.category = if trimmed_cat.is_empty() {
            default_category()
        } else {
            trimmed_cat.to_string()
        };
        app.description = app.description.trim().to_string();

        let mut all = self.read();
        if let Some(pos) = all.iter().position(|existing| existing.id == app.id) {
            let existing = all.remove(pos);
            if app.created_at_ms == 0 {
                app.created_at_ms = existing.created_at_ms;
            }
        }
        if app.created_at_ms == 0 {
            app.created_at_ms = now;
        }
        if app.updated_at_ms == 0 {
            app.updated_at_ms = now;
        }

        all.insert(0, app.clone());
        all.truncate(MAX_SAVED_INTERACTIVE_APPS);
        self.write(&all);
        app
    }

    /// Removes the saved app with `id`. Returns `true` if an entry was removed.
    pub fn remove(&self, id: &str) -> bool {
        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        let before = all.len();
        all.retain(|a| a.id != id);
        if all.len() != before {
            self.write(&all);
            true
        } else {
            false
        }
    }

    fn read(&self) -> Vec<SavedInteractiveApp> {
        let raw = self
            .settings
            .get_string(KEY_SAVED_INTERACTIVE_APPS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_SAVED_INTERACTIVE_APPS,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write(&self, apps: &[SavedInteractiveApp]) {
        if let Ok(json) = serde_json::to_string(apps) {
            self.settings.put_string(KEY_SAVED_INTERACTIVE_APPS, &json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn corrupt_saved_apps_json_is_backed_up_once() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let backup = "gestu_saved_interactive_apps_v1.corrupt-backup";
        let store = SavedAppsStore::new(settings.clone());
        // Absent key: default, no backup.
        assert!(store.list().is_empty());
        assert_eq!(settings.get_string(backup), None);

        // Corrupt value: default, exact bytes backed up.
        settings.put_string(KEY_SAVED_INTERACTIVE_APPS, "corrupt-saved-apps!!");
        assert!(store.list().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-saved-apps!!")
        );

        // Second different corrupt value: backup not overwritten.
        settings.put_string(KEY_SAVED_INTERACTIVE_APPS, "corrupt-again!!");
        assert!(store.list().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-saved-apps!!")
        );
    }
}
