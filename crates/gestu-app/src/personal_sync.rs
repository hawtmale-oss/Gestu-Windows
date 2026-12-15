//! Selective Windows sync over the existing paired relay. No background
//! publishing, no second network listener and no implicit selection.
mod delta;
mod merge;
#[cfg(test)]
mod tests;

use crate::{
    mobile_server::{hash_token, token_expired},
    state::{AppController, UiNotification},
};
use delta::{Ledger, Rows};
use gestu_storage::{
    ConversationStore,
    memory::MemoryStore,
    models::{Conversation, MemoryEntry, PersistedMessage, RelayPairing},
    settings::{AppSettings, KEY_AGENT_MEMORIES},
};
pub(crate) use merge::{Conflict, Review};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
};
use uuid::Uuid;

const SETTINGS: &str = "desktop.personal_sync.v1";
const INDEX: &str = "catalog";
const LIMIT: usize = 64;
static SERIAL: Mutex<()> = Mutex::new(());
type Outcome<T> = Result<T, &'static str>;

fn fresh() -> String {
    Uuid::new_v4().simple().to_string()
}
fn fingerprint(row: &impl Serialize) -> String {
    let bytes = serde_json::to_vec(row).expect("serializable sync fields");
    hex::encode(&Sha256::digest(bytes)[..16])
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(crate) fn binding(settings: &AppSettings, peer: &RelayPairing) -> Option<String> {
    if settings.total_privacy_mode() || settings.relay_pairing().as_ref() != Some(peer) {
        return None;
    }
    let device = settings.find_paired_device_by_token_hash(&hash_token(&peer.secret))?;
    if device.transport != "relay" || token_expired(device.expires_at_epoch_ms, now()) {
        return None;
    }
    Some(fingerprint(&(
        peer.device_id.as_str(),
        device.id,
        peer.phone_pubkey_b64.as_str(),
    )))
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Selection {
    Chat(String, i64),
    Fact(String, i64),
}

impl Selection {
    pub(crate) fn chat(conv: &Conversation) -> Option<Self> {
        (conv.r#type == Conversation::TYPE_CHAT && !conv.archived)
            .then(|| Self::Chat(conv.id.clone(), conv.created_at))
    }
    pub(crate) fn fact(m: &MemoryEntry) -> Self {
        Self::Fact(m.key.clone(), m.created_at)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Policy {
    binding: String,
    generation: String,
    pub(crate) connected: bool,
    pub(crate) selected: BTreeMap<String, Selection>,
    pub(crate) conflicts: Vec<Conflict>,
    receipts: VecDeque<merge::Receipt>,
}

impl Policy {
    fn load(settings: &AppSettings) -> Outcome<Option<Self>> {
        settings
            .get_string(SETTINGS)
            .filter(|s| !s.is_empty())
            .map(|s| serde_json::from_str(&s).map_err(|_| "unreadable_settings"))
            .transpose()
    }

    fn save(&self, settings: &AppSettings) -> Outcome<()> {
        save_json(settings, SETTINGS, self)
    }

    fn ledger_key(&self, stream: &str) -> String {
        format!("{SETTINGS}.{}.{}", self.generation, stream)
    }

    fn forget_ledgers(&self, settings: &AppSettings) {
        settings.remove(&self.ledger_key(INDEX));
        for k in self.selected.keys() {
            settings.remove(&self.ledger_key(k));
        }
    }

    fn select(&mut self, selection: Selection, enabled: bool) -> Outcome<Option<String>> {
        if let Some(key) = self
            .selected
            .iter()
            .find(|(_, item)| **item == selection)
            .map(|(key, _)| key.clone())
        {
            if !enabled {
                self.selected.remove(&key);
                self.conflicts.retain(|c| c.change.share != key);
                return Ok(Some(key));
            }
        } else if enabled {
            if self.selected.len() >= LIMIT {
                return Err("selection_limit");
            }
            self.selected.insert(fresh(), selection);
        }
        Ok(None)
    }
}

fn save_json(settings: &AppSettings, key: &str, value: &impl Serialize) -> Outcome<()> {
    let before = settings.get_string(key);
    let after = serde_json::to_string(value).map_err(|_| "storage_error")?;
    if before.as_deref() == Some(after.as_str())
        || settings
            .raw()
            .compare_and_set_string(key, before.as_deref(), &after)
    {
        Ok(())
    } else {
        Err("storage_error")
    }
}

pub(crate) fn current(settings: &AppSettings, device: &str) -> Option<Policy> {
    Policy::load(settings)
        .ok()
        .flatten()
        .filter(|p| p.binding == device)
}

pub(crate) fn disconnect(settings: &AppSettings) {
    let _lock = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let prior = Policy::load(settings).ok().flatten();
    settings.remove(SETTINGS);
    if let Some(prior) = prior {
        prior.forget_ledgers(settings);
    }
}

pub(crate) enum Action {
    Enable,
    Disable,
    Select(Selection, bool),
    Resolve(Review, bool),
}

pub(crate) fn configure(ctrl: &AppController, device: &str, action: Action) -> Outcome<()> {
    let _lock = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let settings = &ctrl.settings;
    let peer = settings.relay_pairing().ok_or("pairing_changed")?;
    if binding(settings, &peer).as_deref() != Some(device) {
        return Err("pairing_changed");
    }
    if matches!(action, Action::Enable) {
        if current(settings, device).is_some() {
            return Ok(());
        }
        let old = Policy::load(settings).ok().flatten();
        Policy {
            binding: device.to_owned(),
            generation: fresh(),
            ..Default::default()
        }
        .save(settings)?;
        if let Some(old) = old {
            old.forget_ledgers(settings);
        }
        return Ok(());
    }
    let mut policy = current(settings, device).ok_or("sharing_off")?;
    match action {
        Action::Disable => {
            if !settings.raw().compare_and_set_string(
                SETTINGS,
                settings.get_string(SETTINGS).as_deref(),
                "",
            ) {
                return Err("storage_error");
            }
            policy.forget_ledgers(settings);
        }
        Action::Select(selection, enabled) => {
            let removed = policy.select(selection, enabled)?;
            policy.save(settings)?;
            if let Some(key) = removed {
                settings.remove(&policy.ledger_key(&key));
            }
        }
        Action::Resolve(review, phone) => Stores::new(ctrl).resolve(&mut policy, &review, phone)?,
        Action::Enable => unreachable!(),
    }
    Ok(())
}

pub(crate) struct Stores<'a> {
    settings: &'a AppSettings,
    db: &'a ConversationStore,
    memory: &'a MemoryStore,
    ui: Option<&'a AppController>,
}

fn visible(msg: &PersistedMessage) -> bool {
    matches!(msg.role.as_str(), "user" | "assistant")
        && !msg.is_thinking
        && msg.tool_calls.is_empty()
        && msg.tool_call_id.is_none()
        && msg.tool_name.is_none()
        && !msg.content.trim().is_empty()
}

fn editable(msg: &PersistedMessage) -> bool {
    visible(msg)
        && msg.attachments.is_empty()
        && msg.data.is_none()
        && msg.ui_submission.is_none()
        && msg.created_files.is_empty()
        && msg.generated_images.is_empty()
        && msg.story_notes.is_none()
        && msg.reasoning_content.is_none()
}

fn message_rows(conv: &Conversation) -> Outcome<Rows> {
    let mut rows = Rows::new();
    let mut previous: Option<&str> = None;
    for m in conv.messages.iter().filter(|m| visible(m)) {
        delta::add(
            &mut rows,
            &m.id,
            json!({"kind":"message","role":m.role,"text":m.content,
            "at":m.timestamp_epoch_ms,"after":previous,"editable":editable(m)}),
        )?;
        previous = Some(&m.id);
    }
    Ok(rows)
}

fn chat_row(conv: &Conversation) -> Value {
    // Include a small change signal so a phone need not poll every thread.
    let head = fingerprint(
        &conv
            .messages
            .iter()
            .filter(|m| visible(m))
            .map(|m| {
                (
                    &m.id,
                    &m.role,
                    &m.content,
                    m.timestamp_epoch_ms,
                    editable(m),
                )
            })
            .collect::<Vec<_>>(),
    );
    json!({"kind":"chat","text":conv.title,"head":head})
}

fn fact_row(m: &MemoryEntry) -> Value {
    json!({"kind":"memory","key":m.key,"category":m.category,"text":m.content})
}

impl<'a> Stores<'a> {
    pub(crate) fn new(ctrl: &'a AppController) -> Self {
        Self {
            settings: &ctrl.settings,
            db: &ctrl.conversations_db,
            memory: &ctrl.memory_store,
            ui: Some(ctrl),
        }
    }
    fn facts(&self) -> Outcome<Vec<MemoryEntry>> {
        if !self.settings.is_memory_enabled() {
            return Ok(vec![]);
        }
        // A damaged store must not be interpreted as a mass deletion.
        match self.settings.get_string(KEY_AGENT_MEMORIES) {
            Some(raw) if raw.trim().is_empty() => Ok(vec![]),
            Some(raw) => serde_json::from_str(&raw).map_err(|_| "unreadable_memories"),
            None => Ok(vec![]),
        }
    }
    fn chat(&self, id: &str, born: i64) -> Outcome<Option<Conversation>> {
        self.db
            .get_conversation(id)
            .map_err(|_| "storage_error")
            .map(|c| c.filter(|c| c.created_at == born && Selection::chat(c).is_some()))
    }
    fn rows(&self, policy: &Policy, stream: &str) -> Outcome<Rows> {
        if stream != INDEX {
            let Some(Selection::Chat(id, born)) = policy.selected.get(stream) else {
                return Err("unavailable");
            };
            if self.ui.is_some_and(|ui| ui.runtime_for(id).is_active()) {
                return Err("busy");
            }
            return message_rows(&self.chat(id, *born)?.ok_or("unavailable")?);
        }
        let mut rows = Rows::new();
        let mut facts = None;
        for (key, source) in &policy.selected {
            match source {
                Selection::Chat(id, born) => {
                    if let Some(conv) = self.chat(id, *born)? {
                        delta::add(&mut rows, key, chat_row(&conv))?;
                    }
                }
                Selection::Fact(_, _) => {
                    if facts.is_none() {
                        facts = Some(self.facts()?);
                    }
                    if let Some(m) = facts
                        .as_ref()
                        .unwrap()
                        .iter()
                        .find(|m| Selection::fact(m) == *source)
                    {
                        delta::add(&mut rows, key, fact_row(m))?;
                    }
                }
            }
        }
        Ok(rows)
    }

    fn pull(&self, policy: &Policy, stream: &str, cursor: &str) -> Outcome<Value> {
        let rows = self.rows(policy, stream)?;
        let key = policy.ledger_key(stream);
        let stored = self.settings.get_string(&key);
        let saved: Option<Ledger> = stored.as_deref().and_then(|s| serde_json::from_str(s).ok());
        let initialize = saved.is_none();
        let mut ledger = saved.unwrap_or_default();
        if ledger.update(&rows) || initialize {
            save_json(self.settings, &key, &ledger)?;
        }
        Ok(ledger.page(&rows, stream, cursor))
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Pull {
        #[serde(default)]
        stream: Option<String>,
        #[serde(default)]
        cursor: String,
    },
    Change {
        change: merge::Change,
    },
}

fn dispatch(stores: Stores<'_>, peer: &RelayPairing, payload: &Value) -> Option<Value> {
    if payload.get("type")?.as_str()? != "personal_sync" || payload.get("v")?.as_u64()? != 1 {
        return None;
    }
    let request = payload.get("request")?.as_str()?;
    if request.len() > 48
        || request.is_empty()
        || !request
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return None;
    }
    let _lock = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let settings = stores.settings;
    let device = binding(settings, peer)?;
    let mut policy = current(settings, &device)?;
    let result = (|| -> Outcome<Value> {
        let command: Command =
            serde_json::from_value(payload.get("body").ok_or("invalid")?.clone())
                .map_err(|_| "invalid")?;
        if !policy.connected {
            policy.connected = true;
            policy.save(settings)?;
            if let Some(ui) = stores.ui {
                let _ = ui.ui_tx.send(UiNotification::Refresh);
            }
        }
        match command {
            Command::Pull { stream, cursor } => {
                stores.pull(&policy, stream.as_deref().unwrap_or(INDEX), &cursor)
            }
            Command::Change { change } => stores.change(&mut policy, change),
        }
    })();
    if binding(settings, peer).as_deref() != Some(&device) || current(settings, &device).is_none() {
        return None;
    }
    let body = result.unwrap_or_else(|err| json!({"error":err}));
    let reply = json!({"type":"personal_sync_result","v":1,"request":request,"body":body});
    if serde_json::to_vec(&reply).ok()?.len() > delta::MAX_BYTES {
        return None;
    }
    Some(reply)
}

pub(crate) fn handle(ctrl: &AppController, peer: &RelayPairing, payload: &Value) -> Option<Value> {
    dispatch(Stores::new(ctrl), peer, payload)
}
