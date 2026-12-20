use std::sync::Mutex;

use crate::db::lock_recover;
use crate::models::{MemoryCategory, MemoryEntry};
use crate::settings::{
    AppSettings, KEY_AGENT_EVICTED_MEMORIES, KEY_AGENT_MEMORIES, KEY_DAILY_MEMORY_LOG,
    KEY_PENDING_MEMORY_CONSENT_QUEUE, parse_json_or_backup,
};

pub const MAX_MEMORY_ENTRIES: usize = 50;

pub struct MemoryStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl MemoryStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn get_all_memories(&self) -> Vec<MemoryEntry> {
        let _g = lock_recover(&self.lock);
        self.read_memories()
    }

    pub fn get_evicted_memories(&self) -> Vec<MemoryEntry> {
        let _g = lock_recover(&self.lock);
        self.read_evicted()
    }

    pub fn clear_evicted_memories(&self) {
        let _g = lock_recover(&self.lock);
        self.write_evicted(&[]);
    }

    pub fn store(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        source: Option<&str>,
    ) -> MemoryEntry {
        let _g = lock_recover(&self.lock);
        let now = now_epoch_ms();
        let mut current = self.read_memories();
        let trimmed = content.trim();

        let existing_idx = current
            .iter()
            .position(|m| m.key == key)
            .or_else(|| current.iter().position(|m| m.content.trim() == trimmed));

        let stored = if let Some(idx) = existing_idx {
            let mut updated = current[idx].clone();
            updated.content = content.to_string();
            updated.updated_at = now;
            updated.category = category;
            if let Some(src) = source {
                updated.source = Some(src.to_string());
            }
            current[idx] = updated.clone();
            updated
        } else {
            let entry = MemoryEntry {
                key: key.to_string(),
                content: content.to_string(),
                created_at: now,
                updated_at: now,
                category,
                hit_count: 1,
                source: source.map(str::to_string),
            };
            current.push(entry.clone());
            entry
        };

        let mut newly_evicted = Vec::new();
        if current.len() > MAX_MEMORY_ENTRIES {
            let excess = current.len() - MAX_MEMORY_ENTRIES;
            let mut candidates: Vec<MemoryEntry> = current
                .iter()
                .filter(|m| m.key != stored.key)
                .cloned()
                .collect();
            candidates.sort_by(|a, b| {
                a.hit_count
                    .cmp(&b.hit_count)
                    .then_with(|| a.updated_at.cmp(&b.updated_at))
                    .then_with(|| a.created_at.cmp(&b.created_at))
            });
            newly_evicted = candidates.into_iter().take(excess).collect();
            current.retain(|m| !newly_evicted.iter().any(|e| e.key == m.key));
        }

        self.write_memories(&current);

        if !newly_evicted.is_empty() {
            let mut evicted = self.read_evicted();
            evicted.retain(|e| !newly_evicted.iter().any(|n| n.key == e.key));
            evicted.extend(newly_evicted);
            if evicted.len() > MAX_MEMORY_ENTRIES {
                let drop_n = evicted.len() - MAX_MEMORY_ENTRIES;
                evicted.drain(0..drop_n);
            }
            self.write_evicted(&evicted);
        }

        stored
    }

    /// Apply one foreground choice from the project comparison. Never evict, merge a
    /// second key, override a queued decision, or update an entry edited during review.
    pub fn keep_project_fact(
        &self,
        expected: Option<&MemoryEntry>,
        key: &str,
        content: &str,
        category: MemoryCategory,
        source: &str,
    ) -> Result<MemoryEntry, &'static str> {
        let _guard = lock_recover(&self.lock);
        if !self.settings.is_memory_enabled() || self.settings.total_privacy_mode() {
            return Err("Project memory is disabled.");
        }
        let valid = |s: &str, max| {
            !s.trim().is_empty()
                && s.encode_utf16().count() <= max
                && !s.chars().any(char::is_control)
        };
        if !valid(key, 80) || !valid(content, 200) || !valid(source, 120) || key.trim() != key {
            return Err("Invalid project memory.");
        }
        let raw = self.settings.get_string(KEY_AGENT_MEMORIES);
        let mut rows: Vec<MemoryEntry> = serde_json::from_str(raw.as_deref().unwrap_or("[]"))
            .map_err(|_| "The saved memory list is unavailable.")?;
        let queued = self.settings.get_string(KEY_PENDING_MEMORY_CONSENT_QUEUE);
        let pending: Vec<QueuedMemoryProposal> =
            serde_json::from_str(queued.as_deref().unwrap_or("[]"))
                .map_err(|_| "The memory queue is unavailable.")?;
        if pending
            .iter()
            .any(|item| item.key == key || item.content.trim() == content.trim())
        {
            return Err("A pending memory needs review first.");
        }
        let old = rows.iter().find(|item| item.key == key);
        if old != expected || rows.iter().filter(|item| item.key == key).count() > 1 {
            return Err("The local memory changed. Review the current version.");
        }
        if rows
            .iter()
            .any(|item| item.key != key && item.content.trim() == content.trim())
        {
            return Err("Already saved under another name.");
        }
        if old.is_none() && rows.len() + pending.len() >= MAX_MEMORY_ENTRIES {
            return Err("No free memory slot. Existing memories were kept.");
        }
        let now = now_epoch_ms();
        let entry = MemoryEntry {
            key: key.into(),
            content: content.into(),
            category,
            created_at: old.map_or(now, |x| x.created_at),
            updated_at: now,
            hit_count: old.map_or(1, |x| x.hit_count),
            source: Some(source.into()),
        };
        if let Some(index) = rows.iter().position(|item| item.key == key) {
            rows[index] = entry.clone();
        } else {
            rows.push(entry.clone());
        }
        let next = serde_json::to_string(&rows).map_err(|_| "Cannot encode this memory.")?;
        if !self.settings.is_memory_enabled()
            || self.settings.total_privacy_mode()
            || self.settings.get_string(KEY_PENDING_MEMORY_CONSENT_QUEUE) != queued
            || !self.settings.raw().compare_and_set_string(
                KEY_AGENT_MEMORIES,
                raw.as_deref(),
                &next,
            )
        {
            return Err("The local memory was not saved. Check the current version.");
        }
        Ok(entry)
    }

    pub fn update_content(&self, key: &str, content: &str) -> Option<MemoryEntry> {
        let _g = lock_recover(&self.lock);
        let now = now_epoch_ms();
        let mut current = self.read_memories();
        let entry = current.iter_mut().find(|m| m.key == key)?;
        entry.content = content.to_string();
        entry.updated_at = now;
        let out = entry.clone();
        self.write_memories(&current);
        Some(out)
    }

    pub fn reinforce(&self, key: &str) -> Option<MemoryEntry> {
        let _g = lock_recover(&self.lock);
        let now = now_epoch_ms();
        let mut current = self.read_memories();
        let entry = current.iter_mut().find(|m| m.key == key)?;
        entry.hit_count += 1;
        entry.updated_at = now;
        let out = entry.clone();
        self.write_memories(&current);
        Some(out)
    }

    pub fn forget(&self, key: &str) -> bool {
        let _g = lock_recover(&self.lock);
        let mut current = self.read_memories();
        let before = current.len();
        current.retain(|m| m.key != key);
        if current.len() != before {
            self.write_memories(&current);
            true
        } else {
            false
        }
    }

    pub fn get_promotion_candidates(&self, min_hits: i32) -> Vec<MemoryEntry> {
        self.get_all_memories()
            .into_iter()
            .filter(|m| m.hit_count >= min_hits)
            .collect()
    }

    fn read_memories(&self) -> Vec<MemoryEntry> {
        let raw = self
            .settings
            .get_string(KEY_AGENT_MEMORIES)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_AGENT_MEMORIES,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write_memories(&self, list: &[MemoryEntry]) {
        if let Ok(json) = serde_json::to_string(list) {
            self.settings.put_string(KEY_AGENT_MEMORIES, &json);
        }
    }

    fn read_evicted(&self) -> Vec<MemoryEntry> {
        let raw = self
            .settings
            .get_string(KEY_AGENT_EVICTED_MEMORIES)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_AGENT_EVICTED_MEMORIES,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write_evicted(&self, list: &[MemoryEntry]) {
        if let Ok(json) = serde_json::to_string(list) {
            self.settings.put_string(KEY_AGENT_EVICTED_MEMORIES, &json);
        }
    }
}

fn now_epoch_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// --- Episodic Daily Memory Log (`memory_log` / `memory_search`) ---

pub const MAX_DAILY_LOG_ENTRIES: usize = 500;
pub const MAX_DAILY_LOG_ENTRY_CHARS: usize = 500;
const MAX_DAILY_LOG_TAGS: usize = 8;
const MILLIS_PER_DAY: i64 = 86_400_000;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyMemoryEntry {
    pub id: String,
    /// UTC ISO date (`YYYY-MM-DD`).
    pub date: String,
    pub timestamp_ms: i64,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Snapshot of the specific row shown in Windows Settings. Keys and daily
/// log IDs are in separate namespaces, even when imported from other devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryRecord {
    Saved(MemoryEntry),
    Daily(DailyMemoryEntry),
}

pub enum MemoryChange<'a> {
    Edit(&'a str),
    Delete,
}

impl MemoryStore {
    /// Apply a user-reviewed edit or deletion without rewriting unrelated
    /// fields, accepting stale data, or treating an empty edit as deletion.
    pub fn change_record(
        &self,
        expected: &MemoryRecord,
        change: MemoryChange<'_>,
    ) -> Result<(), &'static str> {
        const CHANGED: &str = "This entry changed. Review the current version and try again.";
        let _guard = lock_recover(&self.lock);
        let (list, field, id) = match expected {
            MemoryRecord::Saved(m) => (KEY_AGENT_MEMORIES, "key", m.key.as_str()),
            MemoryRecord::Daily(e) => (KEY_DAILY_MEMORY_LOG, "id", e.id.as_str()),
        };
        let raw = self.settings.get_string(list).ok_or(CHANGED)?;
        let mut rows: Vec<serde_json::Value> = serde_json::from_str(&raw)
            .map_err(|_| "This list could not be read. No changes made.")?;
        let mut matching = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.get(field).and_then(|v| v.as_str()) == Some(id));
        let (index, row) = matching.next().ok_or(CHANGED)?;
        if matching.next().is_some() {
            return Err("More than one entry has this identifier. Nothing was changed.");
        }
        let same = match expected {
            MemoryRecord::Saved(m) => {
                serde_json::from_value::<MemoryEntry>(row.clone()).is_ok_and(|item| item == *m)
            }
            MemoryRecord::Daily(e) => {
                serde_json::from_value::<DailyMemoryEntry>(row.clone()).is_ok_and(|item| item == *e)
            }
        };
        if !same {
            return Err(CHANGED);
        }
        match change {
            MemoryChange::Delete => {
                rows.remove(index);
            }
            MemoryChange::Edit(value) => {
                let value = value.trim();
                if value.is_empty() {
                    return Err("Enter some text or use Delete to remove this entry.");
                }
                if matches!(expected, MemoryRecord::Daily(_))
                    && value.chars().count() > MAX_DAILY_LOG_ENTRY_CHARS
                {
                    return Err(
                        "Daily entries can contain up to 500 characters. Shorten the text to save.",
                    );
                }
                rows[index]["content"] = value.into();
                if matches!(expected, MemoryRecord::Saved(_)) {
                    rows[index]["updatedAt"] = now_epoch_ms().into();
                }
            }
        }
        let next = serde_json::to_string(&rows).map_err(|_| "Could not prepare this change.")?;
        if !self
            .settings
            .raw()
            .compare_and_set_string(list, Some(&raw), &next)
        {
            return Err(
                "Could not save this change. Check that the entry still matches and try again.",
            );
        }
        Ok(())
    }
}

pub struct DailyMemoryLogStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl DailyMemoryLogStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn format_iso_date_utc(epoch_ms: i64) -> String {
        chrono::DateTime::from_timestamp_millis(epoch_ms)
            .unwrap_or_else(chrono::Utc::now)
            .format("%Y-%m-%d")
            .to_string()
    }

    pub fn append(&self, content: &str, tags: &[String], now_ms: Option<i64>) -> DailyMemoryEntry {
        let _g = lock_recover(&self.lock);
        let ts = now_ms.unwrap_or_else(now_epoch_ms);
        let trimmed: String = content
            .trim()
            .chars()
            .take(MAX_DAILY_LOG_ENTRY_CHARS)
            .collect();
        let mut clean_tags = Vec::new();
        for t in tags {
            let norm = t.trim().to_ascii_lowercase();
            if !norm.is_empty() && !clean_tags.contains(&norm) {
                clean_tags.push(norm);
                if clean_tags.len() >= MAX_DAILY_LOG_TAGS {
                    break;
                }
            }
        }
        let entry = DailyMemoryEntry {
            id: uuid::Uuid::new_v4().to_string(),
            date: Self::format_iso_date_utc(ts),
            timestamp_ms: ts,
            content: trimmed,
            tags: clean_tags,
        };
        let mut all = self.read_entries();
        all.push(entry.clone());
        if all.len() > MAX_DAILY_LOG_ENTRIES {
            let drop_n = all.len() - MAX_DAILY_LOG_ENTRIES;
            all.drain(0..drop_n);
        }
        self.write_entries(&all);
        entry
    }

    pub fn get_all(&self) -> Vec<DailyMemoryEntry> {
        let _g = lock_recover(&self.lock);
        self.read_entries()
    }

    /// Replace only `content` of the entry with stable UUID `id`, preserving
    /// its date, timestamp and tags. Content is trimmed and capped like
    /// [`Self::append`]; empty content is a no-op (`None`).
    pub fn update_daily_entry(&self, id: &str, content: &str) -> Option<DailyMemoryEntry> {
        let trimmed: String = content
            .trim()
            .chars()
            .take(MAX_DAILY_LOG_ENTRY_CHARS)
            .collect();
        if trimmed.is_empty() {
            return None;
        }
        let _g = lock_recover(&self.lock);
        let mut all = self.read_entries();
        let entry = all.iter_mut().find(|e| e.id == id)?;
        entry.content = trimmed;
        let out = entry.clone();
        self.write_entries(&all);
        Some(out)
    }

    pub fn recent(&self, days: i32, limit: usize, now_ms: Option<i64>) -> Vec<DailyMemoryEntry> {
        let _g = lock_recover(&self.lock);
        let safe_days = i64::from(days.clamp(1, 365));
        let safe_limit = limit.clamp(1, 50);
        let cutoff = now_ms.unwrap_or_else(now_epoch_ms) - safe_days * MILLIS_PER_DAY;
        self.read_entries()
            .into_iter()
            .rev()
            .filter(|e| e.timestamp_ms >= cutoff)
            .take(safe_limit)
            .collect()
    }

    pub fn search(
        &self,
        query: &str,
        days: Option<i32>,
        limit: usize,
        now_ms: Option<i64>,
    ) -> Vec<DailyMemoryEntry> {
        let _g = lock_recover(&self.lock);
        let safe_limit = limit.clamp(1, 50);
        let ts = now_ms.unwrap_or_else(now_epoch_ms);
        let cutoff = days.map(|d| ts - i64::from(d.clamp(1, 365)) * MILLIS_PER_DAY);
        let pool: Vec<DailyMemoryEntry> = self
            .read_entries()
            .into_iter()
            .filter(|e| cutoff.is_none_or(|c| e.timestamp_ms >= c))
            .collect();

        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        if tokens.is_empty() {
            return pool.into_iter().rev().take(safe_limit).collect();
        }

        let mut scored: Vec<(DailyMemoryEntry, usize)> = pool
            .into_iter()
            .filter_map(|entry| {
                let mut haystack = format!("{} {}", entry.date, entry.content.to_lowercase());
                if !entry.tags.is_empty() {
                    haystack.push(' ');
                    haystack.push_str(&entry.tags.join(" "));
                }
                let score = tokens
                    .iter()
                    .filter(|t| haystack.contains(t.as_str()))
                    .count();
                (score > 0).then_some((entry, score))
            })
            .collect();

        scored.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.timestamp_ms.cmp(&a.0.timestamp_ms))
        });
        scored
            .into_iter()
            .take(safe_limit)
            .map(|(entry, _)| entry)
            .collect()
    }

    pub fn clear(&self) {
        let _g = lock_recover(&self.lock);
        self.write_entries(&[]);
    }

    fn read_entries(&self) -> Vec<DailyMemoryEntry> {
        let raw = self.settings.daily_memory_log_json();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_DAILY_MEMORY_LOG,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write_entries(&self, entries: &[DailyMemoryEntry]) {
        if let Ok(json) = serde_json::to_string(entries) {
            self.settings.set_daily_memory_log_json(&json);
        }
    }
}

// --- Memory Consent Classifier ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserTextOrigin {
    Typed,
    Pasted,
    Dictated,
    Shared,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserTurnContext {
    pub text: Option<String>,
    pub origin: Option<UserTextOrigin>,
    pub has_attachments: bool,
    pub has_ui_submission: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryWriteTool {
    Store,
    Learn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryWriteRequest {
    pub tool: MemoryWriteTool,
    pub key: String,
    pub content: String,
    pub category: MemoryCategory,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryWriteDecision {
    /// Identical memory already stored; refresh timestamp without prompting.
    Skip,
    /// Explicitly stated by user (typed/dictated verbatim span); auto-save without a card.
    Write,
    /// Inferred during interactive chat; raise a consent card.
    Ask,
    /// Inferred during an unattended run; queue for user review later.
    Queue,
    /// Memory is disabled.
    Refuse(&'static str),
}

pub struct MemoryConsentClassifier;

impl MemoryConsentClassifier {
    pub const MAX_USER_TEXT_LENGTH: usize = 600;
    pub const MIN_STATED_CHARS: usize = 12;
    pub const MIN_STATED_TOKENS: usize = 3;
    pub const CODE_MEMORY_DISABLED: &'static str = "memory_consent_disabled";

    pub fn classify(
        request: &MemoryWriteRequest,
        memories: &[MemoryEntry],
        is_memory_enabled: bool,
        is_unattended_run: bool,
        user_turn: Option<&UserTurnContext>,
    ) -> MemoryWriteDecision {
        if !is_memory_enabled {
            return MemoryWriteDecision::Refuse(Self::CODE_MEMORY_DISABLED);
        }

        let existing = memories.iter().find(|m| m.key == request.key).or_else(|| {
            memories
                .iter()
                .find(|m| m.content.trim() == request.content.trim())
        });
        if let Some(ex) = existing
            && Self::changes_nothing(request, ex)
        {
            return MemoryWriteDecision::Skip;
        }

        if Self::is_user_stated(&request.content, user_turn) {
            return MemoryWriteDecision::Write;
        }
        if is_unattended_run {
            MemoryWriteDecision::Queue
        } else {
            MemoryWriteDecision::Ask
        }
    }

    fn changes_nothing(request: &MemoryWriteRequest, existing: &MemoryEntry) -> bool {
        let effective_source = request.source.as_deref().or(existing.source.as_deref());
        existing.content.trim() == request.content.trim()
            && existing.category == request.category
            && effective_source == existing.source.as_deref()
    }

    fn is_user_stated(content: &str, user_turn: Option<&UserTurnContext>) -> bool {
        let Some(turn) = user_turn else {
            return false;
        };
        let Some(text) = turn.text.as_deref() else {
            return false;
        };
        if turn.has_attachments || turn.has_ui_submission {
            return false;
        }
        if !matches!(
            turn.origin,
            Some(UserTextOrigin::Typed | UserTextOrigin::Dictated)
        ) {
            return false;
        }
        if text.chars().count() > Self::MAX_USER_TEXT_LENGTH {
            return false;
        }
        if content.trim().is_empty() || content.contains('`') {
            return false;
        }

        let folded_content = fold_for_match(content);
        if folded_content.chars().count() < Self::MIN_STATED_CHARS {
            return false;
        }
        if folded_content.split(' ').filter(|t| !t.is_empty()).count() < Self::MIN_STATED_TOKENS {
            return false;
        }

        let folded_user = fold_for_match(text);
        let mut search_from = 0usize;
        while let Some(rel) = folded_user[search_from..].find(&folded_content) {
            let start = search_from + rel;
            if Self::has_word_boundaries(&folded_user, start, folded_content.len())
                && !Self::has_negator_or_hedge_before(&folded_user, start)
                && !Self::is_inside_code_fence(&folded_user, start)
            {
                return true;
            }
            // Advance past the current character safely.
            let step = folded_user[start..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
            search_from = start + step;
        }
        false
    }

    fn has_word_boundaries(text: &str, start: usize, byte_len: usize) -> bool {
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = text[start + byte_len..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        before_ok && after_ok
    }

    fn has_negator_or_hedge_before(text: &str, start: usize) -> bool {
        let before = &text[..start];
        let clause_start = before
            .rfind(['.', '!', '?', ';', '\n'])
            .map_or(0, |idx| idx + 1);
        let prefix = &before[clause_start..];
        prefix.split(' ').any(|tok| {
            let word = tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
            NEGATORS.contains(&word) || HEDGES.contains(&word)
        })
    }

    fn is_inside_code_fence(text: &str, start: usize) -> bool {
        text[..start].chars().filter(|&c| c == '`').count() % 2 == 1
    }
}

const NEGATORS: &[&str] = &[
    "not",
    "no",
    "never",
    "none",
    "nobody",
    "nothing",
    "neither",
    "nor",
    "without",
    "hardly",
    "barely",
    "rarely",
    "cannot",
    "can't",
    "cant",
    "won't",
    "wont",
    "wouldn't",
    "wouldnt",
    "shouldn't",
    "shouldnt",
    "couldn't",
    "couldnt",
    "don't",
    "dont",
    "doesn't",
    "doesnt",
    "didn't",
    "didnt",
    "isn't",
    "isnt",
    "aren't",
    "arent",
    "wasn't",
    "wasnt",
    "weren't",
    "werent",
    "hasn't",
    "hasnt",
    "haven't",
    "havent",
    "hadn't",
    "hadnt",
    "mustn't",
    "mustnt",
    "needn't",
    "neednt",
    "stop",
    "quit",
    "avoid",
];

const HEDGES: &[&str] = &[
    "maybe",
    "perhaps",
    "probably",
    "possibly",
    "might",
    "may",
    "could",
    "seems",
    "seem",
    "guess",
    "think",
    "suppose",
    "assume",
    "imagine",
    "if",
    "unless",
    "whether",
    "apparently",
    "allegedly",
    "rumor",
    "rumour",
    "unsure",
    "unclear",
    "likely",
    "unlikely",
];

/// Folds text for verbatim-span matching: strips zero-width characters, normalizes curly quotes
/// and apostrophes, collapses all whitespace (including non-breaking spaces) to single spaces,
/// lowercases, and drops trailing sentence punctuation.
pub fn fold_for_match(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len());
    let mut last_ws = true;
    for ch in text.chars() {
        if matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}') {
            continue;
        }
        let norm = match ch {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => '"',
            c if c.is_whitespace() || matches!(c, '\u{00A0}' | '\u{2007}' | '\u{202F}') => ' ',
            c => c,
        };
        if norm == ' ' {
            if !last_ws {
                out.push(' ');
                last_ws = true;
            }
        } else {
            for lc in norm.to_lowercase() {
                out.push(lc);
            }
            last_ws = false;
        }
    }
    let trimmed = out.trim();
    trimmed
        .trim_end_matches(|c| {
            matches!(
                c,
                '.' | ',' | ';' | ':' | '!' | '?' | '…' | '。' | '，' | '！' | '？'
            )
        })
        .to_string()
}

/// Persisted queue for memory writes inferred during unattended runs (`MemoryWriteDecision::Queue`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMemoryProposal {
    pub id: String,
    pub key: String,
    pub content: String,
    pub category: MemoryCategory,
    pub created_at_ms: i64,
}

pub struct MemoryConsentQueueStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl MemoryConsentQueueStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn enqueue(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
    ) -> QueuedMemoryProposal {
        let _g = lock_recover(&self.lock);
        let proposal = QueuedMemoryProposal {
            id: uuid::Uuid::new_v4().to_string(),
            key: key.to_string(),
            content: content.to_string(),
            category,
            created_at_ms: now_epoch_ms(),
        };
        let mut items = self.read_items();
        items.retain(|p| p.key != key);
        items.push(proposal.clone());
        if items.len() > MAX_MEMORY_ENTRIES {
            let drop_n = items.len() - MAX_MEMORY_ENTRIES;
            items.drain(0..drop_n);
        }
        self.write_items(&items);
        proposal
    }

    pub fn list(&self) -> Vec<QueuedMemoryProposal> {
        let _g = lock_recover(&self.lock);
        self.read_items()
    }

    pub fn remove(&self, id: &str) -> bool {
        let _g = lock_recover(&self.lock);
        let mut items = self.read_items();
        let before = items.len();
        items.retain(|p| p.id != id);
        if items.len() != before {
            self.write_items(&items);
            true
        } else {
            false
        }
    }

    fn read_items(&self) -> Vec<QueuedMemoryProposal> {
        let raw = self.settings.pending_memory_consent_queue_json();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_PENDING_MEMORY_CONSENT_QUEUE,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write_items(&self, items: &[QueuedMemoryProposal]) {
        if let Ok(json) = serde_json::to_string(items) {
            self.settings.set_pending_memory_consent_queue_json(&json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn corrupt_memories_json_is_backed_up_once() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let backup = "agent_memories.corrupt-backup";
        let store = MemoryStore::new(settings.clone());
        // Absent key: default, no backup.
        assert!(store.get_all_memories().is_empty());
        assert_eq!(settings.get_string(backup), None);

        // Corrupt value: default, exact bytes backed up.
        settings.put_string(KEY_AGENT_MEMORIES, "corrupt-memories!!");
        assert!(store.get_all_memories().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-memories!!")
        );

        // Second different corrupt value: backup not overwritten.
        settings.put_string(KEY_AGENT_MEMORIES, "corrupt-again!!");
        assert!(store.get_all_memories().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-memories!!")
        );
    }

    #[test]
    fn deleting_one_log_preserves_similar_rows_and_matching_saved_key() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = MemoryStore::new(settings.clone());
        let log = DailyMemoryLogStore::new(settings.clone());
        let date = Some(1_700_000_000_000);
        let first = log.append("same", &["meeting".into()], date);
        let other = log.append("same", &[], date);
        let saved = store.store(
            &format!("daily:{}", first.id),
            "fact",
            MemoryCategory::General,
            None,
        );
        let row = MemoryRecord::Daily(first);
        store.change_record(&row, MemoryChange::Delete).unwrap();
        assert!(store.change_record(&row, MemoryChange::Delete).is_err());
        assert_eq!(log.get_all(), vec![other.clone()]);
        assert_eq!(store.get_all_memories(), vec![saved.clone()]);
        store
            .change_record(&MemoryRecord::Saved(saved), MemoryChange::Delete)
            .unwrap();
        assert!(
            MemoryStore::new(settings.clone())
                .get_all_memories()
                .is_empty()
        );
        assert_eq!(DailyMemoryLogStore::new(settings).get_all(), vec![other]);
    }

    #[test]
    fn editing_a_log_makes_an_old_delete_confirmation_invalid() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = MemoryStore::new(settings.clone());
        let log = DailyMemoryLogStore::new(settings);
        let first = log.append("original", &["meeting".into()], None);
        let row = MemoryRecord::Daily(first.clone());
        for invalid in ["  ", &"x".repeat(MAX_DAILY_LOG_ENTRY_CHARS + 1)] {
            assert!(
                store
                    .change_record(&row, MemoryChange::Edit(invalid))
                    .is_err()
            );
        }
        store
            .change_record(&row, MemoryChange::Edit("updated"))
            .unwrap();
        assert!(store.change_record(&row, MemoryChange::Delete).is_err());
        assert_eq!(
            log.get_all(),
            vec![DailyMemoryEntry {
                content: "updated".into(),
                ..first
            }]
        );
    }

    #[test]
    fn update_daily_entry_preserves_metadata_and_only_changes_content() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let log = DailyMemoryLogStore::new(settings);
        let created = log.append(
            "original daily note",
            &["Work".to_string()],
            Some(1_700_000_000_000),
        );
        let updated = log
            .update_daily_entry(&created.id, "  edited daily note  ")
            .expect("known id");
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.date, created.date);
        assert_eq!(updated.timestamp_ms, created.timestamp_ms);
        assert_eq!(updated.tags, created.tags);
        assert_eq!(updated.content, "edited daily note");

        let all = log.get_all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].content, "edited daily note");
        assert_eq!(all[0].timestamp_ms, created.timestamp_ms);

        // Unknown id / empty content are no-ops.
        assert!(log.update_daily_entry("no-such-id", "x").is_none());
        assert!(log.update_daily_entry(&created.id, "   ").is_none());
        assert_eq!(log.get_all()[0].content, "edited daily note");
    }
}
