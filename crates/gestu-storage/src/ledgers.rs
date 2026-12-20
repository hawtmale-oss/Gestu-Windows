use std::sync::Mutex;

use crate::db::lock_recover;
use crate::models::{HeartbeatConfig, HeartbeatLogEntry, RunRecord, TrustLedgerEntry};
use crate::settings::{
    AppSettings, KEY_HEARTBEAT_CONFIG, KEY_HEARTBEAT_LOG, KEY_HEARTBEAT_PROMPT, KEY_RUN_LEDGER,
    KEY_TRUST_LEDGER, parse_json_or_backup,
};

const MAX_RUN_RECORDS: usize = 100;
const MAX_HEARTBEAT_LOGS: usize = 40;
const MAX_TRUST_EVENTS: usize = 200;

pub struct RunLedgerStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl RunLedgerStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn records(&self) -> Vec<RunRecord> {
        let _g = lock_recover(&self.lock);
        self.read()
    }

    pub fn get(&self, id: &str) -> Option<RunRecord> {
        self.records().into_iter().find(|r| r.id == id)
    }

    pub fn append(&self, record: RunRecord) {
        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        all.insert(0, record);
        all.truncate(MAX_RUN_RECORDS);
        if let Ok(json) = serde_json::to_string(&all) {
            self.settings.put_string(KEY_RUN_LEDGER, &json);
        }
    }

    fn read(&self) -> Vec<RunRecord> {
        let raw = self.settings.get_string(KEY_RUN_LEDGER).unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_RUN_LEDGER,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }
}

pub struct TrustLedgerStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl TrustLedgerStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn entries(&self) -> Vec<TrustLedgerEntry> {
        let _g = lock_recover(&self.lock);
        self.read()
    }

    pub fn append(&self, entry: TrustLedgerEntry) {
        let _g = lock_recover(&self.lock);
        let mut all = self.read();
        all.insert(0, entry);
        all.truncate(MAX_TRUST_EVENTS);
        if let Ok(json) = serde_json::to_string(&all) {
            self.settings.put_string(KEY_TRUST_LEDGER, &json);
        }
    }

    fn read(&self) -> Vec<TrustLedgerEntry> {
        let raw = self
            .settings
            .get_string(KEY_TRUST_LEDGER)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_TRUST_LEDGER,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }
}

pub struct HeartbeatStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl HeartbeatStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn config(&self) -> HeartbeatConfig {
        let _g = lock_recover(&self.lock);
        let raw = self
            .settings
            .get_string(KEY_HEARTBEAT_CONFIG)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return HeartbeatConfig::default();
        }
        parse_json_or_backup(
            &raw,
            KEY_HEARTBEAT_CONFIG,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    pub fn set_config(&self, cfg: &HeartbeatConfig) {
        let _g = lock_recover(&self.lock);
        if let Ok(json) = serde_json::to_string(cfg) {
            self.settings.put_string(KEY_HEARTBEAT_CONFIG, &json);
        }
    }

    pub fn prompt(&self) -> String {
        self.settings
            .get_string(KEY_HEARTBEAT_PROMPT)
            .unwrap_or_default()
    }

    pub fn set_prompt(&self, prompt: &str) {
        self.settings.put_string(KEY_HEARTBEAT_PROMPT, prompt);
    }

    pub fn logs(&self) -> Vec<HeartbeatLogEntry> {
        let _g = lock_recover(&self.lock);
        let raw = self
            .settings
            .get_string(KEY_HEARTBEAT_LOG)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_HEARTBEAT_LOG,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    pub fn append_log(&self, entry: HeartbeatLogEntry) {
        let _g = lock_recover(&self.lock);
        let mut all = {
            let raw = self
                .settings
                .get_string(KEY_HEARTBEAT_LOG)
                .unwrap_or_default();
            if raw.trim().is_empty() {
                Vec::new()
            } else {
                parse_json_or_backup(
                    &raw,
                    KEY_HEARTBEAT_LOG,
                    |k| self.settings.get_string(k),
                    |k, v| self.settings.put_string(k, v),
                )
            }
        };
        all.insert(0, entry);
        all.truncate(MAX_HEARTBEAT_LOGS);
        if let Ok(json) = serde_json::to_string(&all) {
            self.settings.put_string(KEY_HEARTBEAT_LOG, &json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn corrupt_ledger_json_is_backed_up_once() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let run_backup = "run_ledger.corrupt-backup";
        let trust_backup = "trust_ledger_v1.corrupt-backup";
        let config_backup = "heartbeat_config.corrupt-backup";
        let log_backup = "heartbeat_log.corrupt-backup";
        let run_store = RunLedgerStore::new(settings.clone());
        let trust_store = TrustLedgerStore::new(settings.clone());
        let heartbeat = HeartbeatStore::new(settings.clone());

        // Absent keys: defaults, no backups.
        assert!(run_store.records().is_empty());
        assert!(trust_store.entries().is_empty());
        assert_eq!(heartbeat.config(), HeartbeatConfig::default());
        assert!(heartbeat.logs().is_empty());
        assert_eq!(settings.get_string(run_backup), None);
        assert_eq!(settings.get_string(trust_backup), None);
        assert_eq!(settings.get_string(config_backup), None);
        assert_eq!(settings.get_string(log_backup), None);

        // Corrupt values: defaults, exact bytes backed up.
        settings.put_string(KEY_RUN_LEDGER, "corrupt-run-ledger!!");
        settings.put_string(KEY_TRUST_LEDGER, "corrupt-trust-ledger!!");
        settings.put_string(KEY_HEARTBEAT_CONFIG, "corrupt-heartbeat-config!!");
        settings.put_string(KEY_HEARTBEAT_LOG, "corrupt-heartbeat-log!!");
        assert!(run_store.records().is_empty());
        assert!(trust_store.entries().is_empty());
        assert_eq!(heartbeat.config(), HeartbeatConfig::default());
        assert!(heartbeat.logs().is_empty());
        assert_eq!(
            settings.get_string(run_backup).as_deref(),
            Some("corrupt-run-ledger!!")
        );
        assert_eq!(
            settings.get_string(trust_backup).as_deref(),
            Some("corrupt-trust-ledger!!")
        );
        assert_eq!(
            settings.get_string(config_backup).as_deref(),
            Some("corrupt-heartbeat-config!!")
        );
        assert_eq!(
            settings.get_string(log_backup).as_deref(),
            Some("corrupt-heartbeat-log!!")
        );

        // Second different corrupt values: backups not overwritten.
        settings.put_string(KEY_RUN_LEDGER, "corrupt-again!!");
        settings.put_string(KEY_TRUST_LEDGER, "corrupt-again!!");
        settings.put_string(KEY_HEARTBEAT_CONFIG, "corrupt-again!!");
        settings.put_string(KEY_HEARTBEAT_LOG, "corrupt-again!!");
        assert!(run_store.records().is_empty());
        assert!(trust_store.entries().is_empty());
        assert_eq!(heartbeat.config(), HeartbeatConfig::default());
        assert!(heartbeat.logs().is_empty());
        assert_eq!(
            settings.get_string(run_backup).as_deref(),
            Some("corrupt-run-ledger!!")
        );
        assert_eq!(
            settings.get_string(trust_backup).as_deref(),
            Some("corrupt-trust-ledger!!")
        );
        assert_eq!(
            settings.get_string(config_backup).as_deref(),
            Some("corrupt-heartbeat-config!!")
        );
        assert_eq!(
            settings.get_string(log_backup).as_deref(),
            Some("corrupt-heartbeat-log!!")
        );

        // append_log reads the same log blob through the helper too.
        let append_settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let append_heartbeat = HeartbeatStore::new(append_settings.clone());
        append_settings.put_string(KEY_HEARTBEAT_LOG, "corrupt-append-log!!");
        append_heartbeat.append_log(HeartbeatLogEntry {
            timestamp_epoch_ms: 1,
            success: true,
            error: None,
        });
        assert_eq!(
            append_settings.get_string(log_backup).as_deref(),
            Some("corrupt-append-log!!")
        );
        assert_eq!(append_heartbeat.logs().len(), 1);
    }
}
