//! Merge only plain text selected by the PC owner. A received message is
//! history, never an instruction to run a model, a tool or a scheduled task.
use super::*;
use crate::turn_runtime::{read_recover, write_recover};
use gestu_storage::{
    db::PairedChatEdit,
    memory::{MemoryChange, MemoryRecord},
};
use std::sync::Arc;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    id: Uuid,
    pub(super) share: String,
    #[serde(default)]
    message: Option<String>,
    base: String,
    edit: Edit,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Replace { text: String },
    Delete,
    Append { text: String },
}

impl Change {
    fn text(&self) -> Option<&str> {
        match &self.edit {
            Edit::Replace { text } | Edit::Append { text } => Some(text),
            Edit::Delete => None,
        }
    }
    fn validate(&self) -> Outcome<()> {
        if self.id.is_nil()
            || self.share.len() != 32
            || self.base.len() != 32
            || !self.base.bytes().all(|b| b.is_ascii_hexdigit())
            || self
                .message
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 160)
            || self
                .text()
                .is_some_and(|s| s.trim().is_empty() || s.contains('\0') || s.len() > 8192)
            || (matches!(self.edit, Edit::Append { .. }) && self.message.is_some())
        {
            return Err("invalid");
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Receipt {
    id: Uuid,
    digest: String,
    status: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Conflict {
    pub(super) change: Change,
}

#[derive(Clone)]
pub(crate) struct Review {
    id: Uuid,
    base: String,
    pub(crate) label: String,
    pub(crate) windows: String,
    pub(crate) phone: Option<String>,
    pub(crate) available: bool,
}

enum Target {
    Fact(MemoryEntry),
    Thread(Conversation, Option<usize>),
}

impl Target {
    fn row(&self, share: &str) -> Outcome<Value> {
        let mut rows = Rows::new();
        match self {
            Target::Fact(m) => delta::add(&mut rows, share, fact_row(m))?,
            Target::Thread(c, None) => delta::add(&mut rows, share, chat_row(c))?,
            Target::Thread(c, Some(i)) => {
                return message_rows(c)?
                    .remove(&c.messages[*i].id)
                    .ok_or("unavailable");
            }
        }
        Ok(rows.remove(share).unwrap())
    }
    fn label(&self) -> String {
        match self {
            Self::Fact(m) => format!("Memory · {}", m.key),
            Self::Thread(c, Some(_)) => format!("Message · {}", c.title),
            Self::Thread(_, None) => "Chat title".to_string(),
        }
    }
}

impl Policy {
    fn record(&mut self, change: &Change, status: &str) {
        self.receipts.push_back(Receipt {
            id: change.id,
            digest: fingerprint(change),
            status: status.into(),
        });
        if self.receipts.len() > 256 {
            self.receipts.pop_front();
        }
    }
}

impl Stores<'_> {
    fn target(&self, policy: &Policy, change: &Change) -> Outcome<Target> {
        match policy.selected.get(&change.share).ok_or("unavailable")? {
            selection @ Selection::Fact(_, _) => {
                if change.message.is_some() || matches!(change.edit, Edit::Append { .. }) {
                    return Err("invalid");
                }
                let m = self
                    .facts()?
                    .into_iter()
                    .find(|m| Selection::fact(m) == *selection)
                    .ok_or("unavailable")?;
                Ok(Target::Fact(m))
            }
            Selection::Chat(id, born) => {
                let c = self.chat(id, *born)?.ok_or("unavailable")?;
                if let Some(mid) = &change.message {
                    let i = c
                        .messages
                        .iter()
                        .position(|m| &m.id == mid)
                        .ok_or("unavailable")?;
                    if !editable(&c.messages[i]) {
                        return Err("read_only");
                    }
                    Ok(Target::Thread(c, Some(i)))
                } else {
                    if matches!(change.edit, Edit::Delete) {
                        return Err("unshare_on_pc");
                    }
                    if matches!(change.edit, Edit::Replace { .. })
                        && change.text().unwrap().chars().count() > 256
                    {
                        return Err("invalid");
                    }
                    Ok(Target::Thread(c, None))
                }
            }
        }
    }

    pub(crate) fn review(&self, policy: &Policy, conflict: &Conflict) -> Review {
        let change = &conflict.change;
        let mut view = Review {
            id: change.id,
            base: String::new(),
            label: "Item no longer available".into(),
            windows: "Removed or no longer shared".into(),
            phone: change.text().map(str::to_owned),
            available: false,
        };
        if let Ok(target) = self.target(policy, change)
            && let Ok(row) = target.row(&change.share)
        {
            view.base = row["rev"].as_str().unwrap().to_owned();
            view.label = target.label();
            view.windows = row["text"].as_str().unwrap().to_owned();
            view.available = true;
        }
        view
    }

    // Compare against the exact version shown in the conflict panel as well
    // as the original phone base. Never force-write across another PC edit.
    pub(super) fn resolve(&self, policy: &mut Policy, review: &Review, phone: bool) -> Outcome<()> {
        let i = policy
            .conflicts
            .iter()
            .position(|p| p.change.id == review.id)
            .ok_or("changed")?;
        let change = policy.conflicts[i].change.clone();
        if phone {
            let target = self.target(policy, &change)?;
            if target.row(&change.share)?["rev"] != review.base {
                return Err("changed");
            }
            self.apply(&target, &change)?;
        }
        policy.conflicts.remove(i);
        policy.record(&change, if phone { "applied" } else { "kept_pc" });
        policy.save(self.settings)
    }

    pub(super) fn change(&self, policy: &mut Policy, change: Change) -> Outcome<Value> {
        change.validate()?;
        if !policy.selected.contains_key(&change.share) {
            return Err("unavailable");
        }
        if let Some(receipt) = policy.receipts.iter().find(|r| r.id == change.id) {
            if receipt.digest != fingerprint(&change) {
                return Err("id_reused");
            }
            return Ok(json!({"status":receipt.status}));
        }
        if let Some(existing) = policy.conflicts.iter().find(|c| c.change.id == change.id) {
            if fingerprint(&existing.change) != fingerprint(&change) {
                return Err("id_reused");
            }
            return Ok(json!({"status":"conflict"}));
        }
        let target = self.target(policy, &change)?;
        let row = target.row(&change.share)?;
        let append = matches!(change.edit, Edit::Append { .. });
        if append
            && let Target::Thread(c, _) = &target
            && c.messages.iter().any(|m| m.id == change.id.to_string())
        {
            return Err("id_reused");
        }
        let same = !append && row["text"].as_str() == change.text();
        // Appends commute with another append. They cannot rewrite a turn.
        if !same && !append && row["rev"] != change.base {
            if policy.conflicts.len() >= 16 {
                return Err("review_full");
            }
            if policy
                .conflicts
                .iter()
                .any(|c| c.change.share == change.share && c.change.message == change.message)
            {
                return Err("review_pending");
            }
            policy.conflicts.push(Conflict { change });
            policy.save(self.settings)?;
            if let Some(ui) = self.ui {
                let _=ui.ui_tx.send(UiNotification::StatusMessage(
                    "Phone sync needs a decision. Open Settings → Developer & Diagnostics → Chat & memory sync.".into()));
                let _ = ui.ui_tx.send(UiNotification::Refresh);
            }
            return Ok(json!({"status":"conflict"}));
        }
        if !same {
            self.apply(&target, &change)?;
        }
        policy.record(&change, "applied");
        policy.save(self.settings)?;
        Ok(json!({"status":"applied"}))
    }

    fn apply(&self, target: &Target, change: &Change) -> Outcome<()> {
        if self.settings.total_privacy_mode() {
            return Err("paused");
        }
        match target {
            Target::Fact(m) => {
                if !self.settings.is_memory_enabled() {
                    return Err("paused");
                }
                self.memory
                    .change_record(
                        &MemoryRecord::Saved(m.clone()),
                        match change.text() {
                            None => MemoryChange::Delete,
                            Some(text) => MemoryChange::Edit(text),
                        },
                    )
                    .map_err(|_| "changed")?;
            }
            Target::Thread(c, index) => {
                let id = change.id.to_string();
                let edit = match (index, &change.edit) {
                    (_, Edit::Append { text }) => PairedChatEdit::Append(&id, text),
                    (Some(i), _) => PairedChatEdit::Message(*i, change.text()),
                    (None, Edit::Replace { text }) => PairedChatEdit::Title(text.trim()),
                    _ => return Err("invalid"),
                };
                // Never replace an unsaved draft or a stream in progress.
                let active = self.ui.map(|ui| read_recover(&ui.current_conversation_id));
                let mut visible = self
                    .ui
                    .filter(|_| active.as_deref().is_some_and(|id| *id == c.id))
                    .map(|ui| write_recover(&ui.chat_messages));
                if self.ui.is_some_and(|ui| ui.runtime_for(&c.id).is_active())
                    || visible.as_ref().is_some_and(|list| {
                        list.len() != c.messages.len()
                            || list.iter().zip(&c.messages).any(|(m, p)| {
                                m.pending || m.id != p.id || m.text() != p.to_chat_message().text()
                            })
                    })
                {
                    return Err("busy");
                }
                if !self
                    .db
                    .apply_paired_edit(c, edit, now())
                    .map_err(|_| "storage_error")?
                {
                    return Err("changed");
                }
                if let Some(list) = visible.as_mut() {
                    let fresh = self
                        .db
                        .get_conversation(&c.id)
                        .map_err(|_| "storage_error")?
                        .ok_or("changed")?;
                    **list = Arc::new(fresh.messages.iter().map(|m| m.to_chat_message()).collect());
                }
                drop(visible);
                drop(active);
                if let Some(ui) = self.ui {
                    ui.refresh_saved_conversation(&c.id);
                }
            }
        }
        if let Some(ui) = self.ui {
            let _ = ui.ui_tx.send(UiNotification::Refresh);
        }
        Ok(())
    }
}
