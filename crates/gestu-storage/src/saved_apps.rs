use std::sync::Mutex;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::settings::{AppSettings, KEY_SAVED_INTERACTIVE_APPS};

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
        let _g = self.lock.lock().expect("saved apps lock poisoned");
        self.read()
    }

    /// Looks up a saved app by `id`.
    pub fn get(&self, id: &str) -> Option<SavedInteractiveApp> {
        let _g = self.lock.lock().expect("saved apps lock poisoned");
        self.read().into_iter().find(|a| a.id == id)
    }

    /// Inserts a new app or updates an existing app with the same `id`, moving it to the front
    /// (newest-first) and enforcing the 30-item cap by dropping the oldest entries.
    pub fn save_or_update(&self, mut app: SavedInteractiveApp) -> SavedInteractiveApp {
        let _g = self.lock.lock().expect("saved apps lock poisoned");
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
        let _g = self.lock.lock().expect("saved apps lock poisoned");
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
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn write(&self, apps: &[SavedInteractiveApp]) {
        if let Ok(json) = serde_json::to_string(apps) {
            self.settings.put_string(KEY_SAVED_INTERACTIVE_APPS, &json);
        }
    }
}
