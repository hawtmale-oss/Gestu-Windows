use std::sync::Mutex;

use crate::models::{HeartbeatConfig, HeartbeatLogEntry, RunRecord, TrustLedgerEntry};
use crate::settings::{
    AppSettings, KEY_HEARTBEAT_CONFIG, KEY_HEARTBEAT_LOG, KEY_HEARTBEAT_PROMPT, KEY_RUN_LEDGER,
    KEY_TRUST_LEDGER,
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
        let _g = self.lock.lock().expect("run ledger lock poisoned");
        self.read()
    }

    pub fn get(&self, id: &str) -> Option<RunRecord> {
        self.records().into_iter().find(|r| r.id == id)
    }

    pub fn append(&self, record: RunRecord) {
        let _g = self.lock.lock().expect("run ledger lock poisoned");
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
        serde_json::from_str(&raw).unwrap_or_default()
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
        let _g = self.lock.lock().expect("trust ledger lock poisoned");
        self.read()
    }

    pub fn append(&self, entry: TrustLedgerEntry) {
        let _g = self.lock.lock().expect("trust ledger lock poisoned");
        let mut all = self.read();
        all.insert(0, entry);
        all.truncate(MAX_TRUST_EVENTS);
        if let Ok(json) = serde_json::to_string(&all) {
            self.settings.put_string(KEY_TRUST_LEDGER, &json);
        }
    }

    fn read(&self) -> Vec<TrustLedgerEntry> {
        let raw = self.settings.get_string(KEY_TRUST_LEDGER).unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        serde_json::from_str(&raw).unwrap_or_default()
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
        let _g = self.lock.lock().expect("heartbeat lock poisoned");
        let raw = self
            .settings
            .get_string(KEY_HEARTBEAT_CONFIG)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return HeartbeatConfig::default();
        }
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn set_config(&self, cfg: &HeartbeatConfig) {
        let _g = self.lock.lock().expect("heartbeat lock poisoned");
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
        let _g = self.lock.lock().expect("heartbeat lock poisoned");
        let raw = self.settings.get_string(KEY_HEARTBEAT_LOG).unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn append_log(&self, entry: HeartbeatLogEntry) {
        let _g = self.lock.lock().expect("heartbeat lock poisoned");
        let mut all = {
            let raw = self.settings.get_string(KEY_HEARTBEAT_LOG).unwrap_or_default();
            if raw.trim().is_empty() {
                Vec::new()
            } else {
                serde_json::from_str(&raw).unwrap_or_default()
            }
        };
        all.insert(0, entry);
        all.truncate(MAX_HEARTBEAT_LOGS);
        if let Ok(json) = serde_json::to_string(&all) {
            self.settings.put_string(KEY_HEARTBEAT_LOG, &json);
        }
    }
}
