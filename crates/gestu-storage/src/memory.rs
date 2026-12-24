use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use crate::db::{
    ConversationStore, MemoryFtsRow, ensure_memory_fts_table, lock_recover,
    search_memory_fts_on_conn, sync_memory_fts_on_conn,
};
use crate::models::{MemoryCategory, MemoryEntry};
use crate::settings::{
    AppSettings, KEY_AGENT_EVICTED_MEMORIES, KEY_AGENT_MEMORIES, KEY_DAILY_MEMORY_LOG,
    KEY_MEMORY_ENABLED, KEY_MEMORY_WRITES_ENABLED, KEY_PENDING_MEMORY_CONSENT_QUEUE,
    KEY_TOOL_PREFIX, parse_json_or_backup,
};
use gestu_crypto::SettingsBatch;

pub const MAX_MEMORY_ENTRIES: usize = 50;
pub const MAX_EVICTED_MEMORY_ARCHIVE: usize = 5_000;

enum MemoryFtsBackend {
    Persistent(Arc<ConversationStore>),
    InMemory(Mutex<rusqlite::Connection>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedMemoryHit<T> {
    pub entry: T,
    pub score: f64,
}

#[derive(Debug, Clone, Default)]
pub struct RankedMemorySearch {
    pub memories: Vec<RankedMemoryHit<MemoryEntry>>,
    pub evicted_matches: Vec<RankedMemoryHit<MemoryEntry>>,
    pub daily_matches: Vec<RankedMemoryHit<DailyMemoryEntry>>,
}

pub struct MemoryStore {
    settings: AppSettings,
    lock: Mutex<()>,
    fts: MemoryFtsBackend,
    last_fts_fingerprint: Mutex<Option<u64>>,
}

fn new_in_memory_fts() -> Mutex<rusqlite::Connection> {
    let conn = rusqlite::Connection::open_in_memory()
        .expect("in-memory SQLite FTS5 connection should open");
    let _ = ensure_memory_fts_table(&conn);
    Mutex::new(conn)
}

fn fingerprint_raw_lists(active: &str, evicted: &str, daily: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    active.hash(&mut hasher);
    0xffu8.hash(&mut hasher);
    evicted.hash(&mut hasher);
    0xfeu8.hash(&mut hasher);
    daily.hash(&mut hasher);
    hasher.finish()
}

impl MemoryStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
            fts: MemoryFtsBackend::InMemory(new_in_memory_fts()),
            last_fts_fingerprint: Mutex::new(None),
        }
    }

    pub fn with_db(settings: AppSettings, db: Arc<ConversationStore>) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
            fts: MemoryFtsBackend::Persistent(db),
            last_fts_fingerprint: Mutex::new(None),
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
            if evicted.len() > MAX_EVICTED_MEMORY_ARCHIVE {
                let drop_n = evicted.len() - MAX_EVICTED_MEMORY_ARCHIVE;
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
        self.get_all_memories()
            .into_iter()
            .find(|row| row.key == key)
            .is_some_and(|row| {
                self.change_record(&MemoryRecord::Saved(row), MemoryChange::Delete)
                    .is_ok()
            })
    }

    pub fn forget_approved(&self, entry: &MemoryEntry) -> Result<(), &'static str> {
        self.change_checked(
            &MemoryRecord::Saved(entry.clone()),
            MemoryChange::Delete,
            true,
        )
    }

    /// Commit the reviewed rule and its memory permission checks together.
    pub fn replace_soul_approved(
        &self,
        expected: Option<&str>,
        replacement: &str,
    ) -> Result<(), &'static str> {
        use crate::settings::KEY_SOUL;
        let _guard = lock_recover(&self.lock);
        let snapshot = write_snapshot(&self.settings, "update_soul", KEY_SOUL)?;
        if snapshot.string(KEY_SOUL) != expected {
            return Err(CHANGED);
        }
        let mut changes = SettingsBatch::default();
        changes.put_string(KEY_SOUL, replacement);
        publish(&self.settings, &snapshot, &changes)
    }

    pub fn reinforce_approved(
        &self,
        entry: &MemoryEntry,
        promote: bool,
    ) -> Result<MemoryEntry, &'static str> {
        use crate::settings::{DEFAULT_SOUL, KEY_SOUL};
        let _guard = lock_recover(&self.lock);
        let tool = if promote {
            "promote_learning"
        } else {
            "memory_reinforce"
        };
        let snapshot = write_snapshot(&self.settings, tool, KEY_SOUL)?;
        let mut changes = SettingsBatch::default();
        let mut rows: Vec<MemoryEntry> = read_list(&snapshot, KEY_AGENT_MEMORIES)?;
        let mut matches = rows.iter_mut().filter(|row| row.key == entry.key);
        let row = matches.next().ok_or(CHANGED)?;
        if row != entry || matches.next().is_some() {
            return Err(CHANGED);
        }
        row.hit_count = row.hit_count.saturating_add(1);
        row.updated_at = now_epoch_ms();
        let updated = row.clone();
        set_list(&mut changes, KEY_AGENT_MEMORIES, &rows)?;
        if promote {
            let mut soul = snapshot
                .string(KEY_SOUL)
                .unwrap_or(DEFAULT_SOUL)
                .to_string();
            if !soul.contains(entry.content.trim()) {
                if !soul.is_empty() && !soul.ends_with('\n') {
                    soul.push('\n');
                }
                soul.push_str(entry.content.trim());
                changes.put_string(KEY_SOUL, &soul);
            }
        }
        publish(&self.settings, &snapshot, &changes)?;
        Ok(updated)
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

    fn ensure_fts_synced_with(
        &self,
        active_raw: &str,
        evicted_raw: &str,
        daily_raw: &str,
        active: &[MemoryEntry],
        evicted: &[MemoryEntry],
        daily: &[DailyMemoryEntry],
    ) {
        let fp = fingerprint_raw_lists(active_raw, evicted_raw, daily_raw);
        if *lock_recover(&self.last_fts_fingerprint) == Some(fp) {
            return;
        }
        let mut rows = Vec::with_capacity(active.len() + evicted.len() + daily.len());
        for m in active {
            rows.push(MemoryFtsRow {
                kind: "active".into(),
                entry_id: m.key.clone(),
                key: m.key.clone(),
                content: m.content.clone(),
                tags: m.category.as_str().to_string(),
            });
        }
        for m in evicted {
            rows.push(MemoryFtsRow {
                kind: "evicted".into(),
                entry_id: m.key.clone(),
                key: m.key.clone(),
                content: m.content.clone(),
                tags: m.category.as_str().to_string(),
            });
        }
        for d in daily {
            rows.push(MemoryFtsRow {
                kind: "daily".into(),
                entry_id: d.id.clone(),
                key: d.date.clone(),
                content: d.content.clone(),
                tags: d.tags.join(" "),
            });
        }
        let ok = match &self.fts {
            MemoryFtsBackend::Persistent(db) => db.sync_memory_fts(&rows).is_ok(),
            MemoryFtsBackend::InMemory(conn) => {
                let c = lock_recover(conn);
                sync_memory_fts_on_conn(&c, &rows).is_ok()
            }
        };
        if ok {
            *lock_recover(&self.last_fts_fingerprint) = Some(fp);
        }
    }

    /// Searches active, evicted, and episodic daily memories using SQLite FTS5/BM25 (Porter
    /// stemming + prefix matching + hit/recency boost), falling back to substring matching when
    /// FTS returns no hits (e.g., mid-word or symbol queries).
    pub fn search_ranked(
        &self,
        query: &str,
        include_active: bool,
        include_evicted: bool,
        include_daily: bool,
        days: Option<i32>,
        limit: usize,
    ) -> RankedMemorySearch {
        let _g = lock_recover(&self.lock);
        let safe_limit = limit.clamp(1, 50);
        let active_raw = self
            .settings
            .get_string(KEY_AGENT_MEMORIES)
            .unwrap_or_default();
        let evicted_raw = self
            .settings
            .get_string(KEY_AGENT_EVICTED_MEMORIES)
            .unwrap_or_default();
        let daily_raw = self
            .settings
            .get_string(KEY_DAILY_MEMORY_LOG)
            .unwrap_or_default();

        let parse_entries = |raw: &str, key: &str| -> Vec<MemoryEntry> {
            if raw.trim().is_empty() {
                return Vec::new();
            }
            parse_json_or_backup(
                raw,
                key,
                |k| self.settings.get_string(k),
                |k, v| self.settings.put_string(k, v),
            )
        };
        let parse_daily = |raw: &str| -> Vec<DailyMemoryEntry> {
            if raw.trim().is_empty() {
                return Vec::new();
            }
            parse_json_or_backup(
                raw,
                KEY_DAILY_MEMORY_LOG,
                |k| self.settings.get_string(k),
                |k, v| self.settings.put_string(k, v),
            )
        };

        let active = parse_entries(&active_raw, KEY_AGENT_MEMORIES);
        let evicted = parse_entries(&evicted_raw, KEY_AGENT_EVICTED_MEMORIES);
        let daily_all = parse_daily(&daily_raw);

        // Fast-path: if there are no stored entries in any requested bucket, return immediately
        // without acquiring the SQLCipher connection lock or running an FTS5 write transaction.
        let any_requested = (include_active && !active.is_empty())
            || (include_evicted && !evicted.is_empty())
            || (include_daily && !daily_all.is_empty());
        if !any_requested {
            return RankedMemorySearch::default();
        }

        let now = now_epoch_ms();
        let cutoff = days.map(|d| now - i64::from(d.clamp(1, 365)) * MILLIS_PER_DAY);
        let trimmed = query.trim();

        let mut out = RankedMemorySearch::default();
        if trimmed.is_empty() {
            if include_active {
                let mut sorted = active;
                sorted.sort_by(|a, b| {
                    b.hit_count
                        .cmp(&a.hit_count)
                        .then_with(|| b.updated_at.cmp(&a.updated_at))
                });
                out.memories = sorted
                    .into_iter()
                    .take(safe_limit)
                    .map(|e| {
                        let s = e.hit_count as f64;
                        RankedMemoryHit { entry: e, score: s }
                    })
                    .collect();
            }
            if include_evicted {
                let mut sorted = evicted;
                sorted.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                out.evicted_matches = sorted
                    .into_iter()
                    .take(safe_limit)
                    .map(|e| RankedMemoryHit {
                        entry: e,
                        score: 0.0,
                    })
                    .collect();
            }
            if include_daily {
                out.daily_matches = daily_all
                    .into_iter()
                    .rev()
                    .filter(|d| cutoff.is_none_or(|c| d.timestamp_ms >= c))
                    .take(safe_limit)
                    .map(|d| RankedMemoryHit {
                        entry: d,
                        score: 0.0,
                    })
                    .collect();
            }
            return out;
        }

        // Sync FTS5 index with current active/evicted/daily snapshots (reusing already-parsed lists).
        self.ensure_fts_synced_with(
            &active_raw,
            &evicted_raw,
            &daily_raw,
            &active,
            &evicted,
            &daily_all,
        );
        let fts_hits = match &self.fts {
            MemoryFtsBackend::Persistent(db) => {
                db.search_memory_fts(trimmed, (safe_limit * 6).max(60))
                    .unwrap_or_default()
            }
            MemoryFtsBackend::InMemory(conn) => {
                let c = lock_recover(conn);
                search_memory_fts_on_conn(&c, trimmed, (safe_limit * 6).max(60))
                    .unwrap_or_default()
            }
        };

        let boost_memory = |bm25_neg: f64, entry: &MemoryEntry| -> f64 {
            let base = (-bm25_neg).max(0.0);
            let hit_boost = 1.0 + (entry.hit_count.max(0) as f64).ln_1p() * 0.15;
            let age_days = ((now - entry.updated_at).max(0) as f64) / (MILLIS_PER_DAY as f64);
            let recency_boost = 1.0 + 0.1 / (1.0 + age_days / 30.0);
            base * hit_boost * recency_boost
        };

        for hit in fts_hits {
            match hit.kind.as_str() {
                "active" if include_active => {
                    if let Some(m) = active.iter().find(|m| m.key == hit.entry_id) {
                        let score = boost_memory(hit.rank, m);
                        out.memories.push(RankedMemoryHit {
                            entry: m.clone(),
                            score,
                        });
                    }
                }
                "evicted" if include_evicted => {
                    if let Some(m) = evicted.iter().find(|m| m.key == hit.entry_id) {
                        let score = boost_memory(hit.rank, m);
                        out.evicted_matches.push(RankedMemoryHit {
                            entry: m.clone(),
                            score,
                        });
                    }
                }
                "daily" if include_daily => {
                    if let Some(d) = daily_all.iter().find(|d| d.id == hit.entry_id)
                        && cutoff.is_none_or(|c| d.timestamp_ms >= c)
                    {
                        let base = (-hit.rank).max(0.0);
                        let age_days =
                            ((now - d.timestamp_ms).max(0) as f64) / (MILLIS_PER_DAY as f64);
                        let score = base * (1.0 + 0.1 / (1.0 + age_days / 30.0));
                        out.daily_matches.push(RankedMemoryHit {
                            entry: d.clone(),
                            score,
                        });
                    }
                }
                _ => {}
            }
        }

        // Substring fallback if FTS returned nothing for a requested bucket (e.g. symbol/infix queries).
        let q_lower = trimmed.to_ascii_lowercase();
        let q_tokens: Vec<&str> = q_lower
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .collect();
        if include_active && out.memories.is_empty() && !q_tokens.is_empty() {
            for m in &active {
                let hay = format!("{} {}", m.key, m.content).to_ascii_lowercase();
                let matches = q_tokens.iter().filter(|t| hay.contains(**t)).count();
                if matches > 0 {
                    out.memories.push(RankedMemoryHit {
                        entry: m.clone(),
                        score: matches as f64 + (m.hit_count as f64) * 0.05,
                    });
                }
            }
        }
        if include_evicted && out.evicted_matches.is_empty() && !q_tokens.is_empty() {
            for m in &evicted {
                let hay = format!("{} {}", m.key, m.content).to_ascii_lowercase();
                let matches = q_tokens.iter().filter(|t| hay.contains(**t)).count();
                if matches > 0 {
                    out.evicted_matches.push(RankedMemoryHit {
                        entry: m.clone(),
                        score: matches as f64,
                    });
                }
            }
        }
        if include_daily && out.daily_matches.is_empty() && !q_tokens.is_empty() {
            for d in &daily_all {
                if cutoff.is_some_and(|c| d.timestamp_ms < c) {
                    continue;
                }
                let hay = format!("{} {} {}", d.date, d.content, d.tags.join(" "))
                    .to_ascii_lowercase();
                let matches = q_tokens.iter().filter(|t| hay.contains(**t)).count();
                if matches > 0 {
                    out.daily_matches.push(RankedMemoryHit {
                        entry: d.clone(),
                        score: matches as f64,
                    });
                }
            }
        }

        out.memories.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.entry.updated_at.cmp(&a.entry.updated_at))
        });
        out.memories.truncate(safe_limit);
        out.evicted_matches.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.entry.updated_at.cmp(&a.entry.updated_at))
        });
        out.evicted_matches.truncate(safe_limit);
        out.daily_matches.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.entry.timestamp_ms.cmp(&a.entry.timestamp_ms))
        });
        out.daily_matches.truncate(safe_limit);
        out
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
        self.change_checked(expected, change, false)
    }

    fn change_checked(
        &self,
        expected: &MemoryRecord,
        change: MemoryChange<'_>,
        tool_forget: bool,
    ) -> Result<(), &'static str> {
        let _guard = lock_recover(&self.lock);
        let (list, field, id) = match expected {
            MemoryRecord::Saved(m) => (KEY_AGENT_MEMORIES, "key", m.key.as_str()),
            MemoryRecord::Daily(e) => (KEY_DAILY_MEMORY_LOG, "id", e.id.as_str()),
        };
        let snapshot = if tool_forget {
            write_snapshot(
                &self.settings,
                "memory_forget",
                KEY_PENDING_MEMORY_CONSENT_QUEUE,
            )?
        } else {
            self.settings
                .raw()
                .snapshot(&[list.into(), KEY_PENDING_MEMORY_CONSENT_QUEUE.into()])
        };
        let mut changes = SettingsBatch::default();
        let raw = snapshot.string(list).ok_or(CHANGED)?;
        let mut rows: Vec<serde_json::Value> = serde_json::from_str(raw)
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
                if let MemoryRecord::Saved(saved) = expected {
                    let mut pending: Vec<QueuedMemoryProposal> =
                        read_list(&snapshot, KEY_PENDING_MEMORY_CONSENT_QUEUE)?;
                    let count = pending.len();
                    pending.retain(|p| {
                        p.key != saved.key
                            && p.content.trim() != saved.content.trim()
                            && p.previous.as_ref().is_none_or(|old| old.key != saved.key)
                    });
                    if pending.len() != count {
                        set_list(&mut changes, KEY_PENDING_MEMORY_CONSENT_QUEUE, &pending)?;
                    }
                }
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
        set_list(&mut changes, list, &rows)?;
        publish(&self.settings, &snapshot, &changes)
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
        let entry = Self::new_entry(content, tags, now_ms);
        let mut all = self.read_entries();
        Self::push_entry(&mut all, &entry);
        self.write_entries(&all);
        entry
    }

    pub fn append_approved(
        &self,
        content: &str,
        tags: &[String],
    ) -> Result<DailyMemoryEntry, &'static str> {
        let _guard = lock_recover(&self.lock);
        let snapshot = write_snapshot(&self.settings, "memory_log", KEY_DAILY_MEMORY_LOG)?;
        let mut all = read_list(&snapshot, KEY_DAILY_MEMORY_LOG)?;
        let entry = Self::new_entry(content, tags, None);
        Self::push_entry(&mut all, &entry);
        let mut changes = SettingsBatch::default();
        set_list(&mut changes, KEY_DAILY_MEMORY_LOG, &all)?;
        publish(&self.settings, &snapshot, &changes)?;
        Ok(entry)
    }

    fn new_entry(content: &str, tags: &[String], now_ms: Option<i64>) -> DailyMemoryEntry {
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
        DailyMemoryEntry {
            id: uuid::Uuid::new_v4().to_string(),
            date: Self::format_iso_date_utc(ts),
            timestamp_ms: ts,
            content: trimmed,
            tags: clean_tags,
        }
    }

    fn push_entry(all: &mut Vec<DailyMemoryEntry>, entry: &DailyMemoryEntry) {
        all.push(entry.clone());
        if all.len() > MAX_DAILY_LOG_ENTRIES {
            let drop_n = all.len() - MAX_DAILY_LOG_ENTRIES;
            all.drain(0..drop_n);
        }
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
    /// Identical memory already stored. Leave its timestamp and metadata unchanged.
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

        let existing = request.target(memories);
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<MemoryEntry>,
}

const CHANGED: &str = "This memory or its settings changed. Review the current version.";

fn write_snapshot(
    settings: &AppSettings,
    tool: &str,
    extra: &str,
) -> Result<SettingsBatch, &'static str> {
    let toggle = format!("{KEY_TOOL_PREFIX}{tool}");
    let snapshot = settings.raw().snapshot(&[
        KEY_MEMORY_ENABLED.into(),
        KEY_MEMORY_WRITES_ENABLED.into(),
        toggle.clone(),
        KEY_AGENT_MEMORIES.into(),
        extra.into(),
    ]);
    if [KEY_MEMORY_ENABLED, KEY_MEMORY_WRITES_ENABLED, &toggle]
        .iter()
        .any(|key| snapshot.boolean(key) == Some(false))
    {
        return Err("This memory operation is disabled in Settings.");
    }
    Ok(snapshot)
}

fn read_list<T: serde::de::DeserializeOwned>(
    snapshot: &SettingsBatch,
    key: &str,
) -> Result<Vec<T>, &'static str> {
    serde_json::from_str(snapshot.string(key).unwrap_or("[]"))
        .map_err(|_| "Could not read the memory list. No changes made.")
}

fn set_list<T: serde::Serialize>(
    changes: &mut SettingsBatch,
    key: &str,
    rows: &[T],
) -> Result<(), &'static str> {
    let json = serde_json::to_string(rows).map_err(|_| "Could not encode this change.")?;
    changes.put_string(key, &json);
    Ok(())
}

fn publish(
    settings: &AppSettings,
    expected: &SettingsBatch,
    changes: &SettingsBatch,
) -> Result<(), &'static str> {
    settings
        .raw()
        .commit(expected, changes)
        .then_some(())
        .ok_or(CHANGED)
}

impl MemoryWriteTool {
    fn id(self) -> &'static str {
        match self {
            Self::Store => "memory_store",
            Self::Learn => "memory_learn",
        }
    }
}

impl MemoryWriteRequest {
    pub fn target<'a>(&self, saved: &'a [MemoryEntry]) -> Option<&'a MemoryEntry> {
        saved.iter().find(|m| m.key == self.key).or_else(|| {
            saved
                .iter()
                .find(|m| m.content.trim() == self.content.trim())
        })
    }

    fn check_target(
        &self,
        saved: &[MemoryEntry],
        previous: Option<&MemoryEntry>,
    ) -> Result<(), &'static str> {
        let valid = |s: &str, max| {
            !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
        };
        if !valid(&self.key, 120)
            || !valid(&self.content, 220)
            || self.source.as_deref().is_some_and(|s| !valid(s, 120))
        {
            return Err("Invalid memory request.");
        }
        if self.target(saved) != previous
            || saved.iter().filter(|row| row.key == self.key).count() > 1
        {
            return Err(CHANGED);
        }
        if previous.is_some_and(|old| old.key != self.key) {
            return Err("This content is already saved under another key.");
        }
        if previous.is_none() && saved.len() >= MAX_MEMORY_ENTRIES {
            return Err("No free memory slot. Existing memories were kept.");
        }
        Ok(())
    }

    fn prepare(
        &self,
        snapshot: &SettingsBatch,
        previous: Option<&MemoryEntry>,
        changes: &mut SettingsBatch,
    ) -> Result<MemoryEntry, &'static str> {
        let mut rows = read_list(snapshot, KEY_AGENT_MEMORIES)?;
        self.check_target(&rows, previous)?;
        let now = now_epoch_ms();
        let stored = MemoryEntry {
            key: self.key.clone(),
            content: self.content.clone(),
            category: self.category,
            source: self
                .source
                .clone()
                .or_else(|| previous.and_then(|old| old.source.clone())),
            created_at: previous.map_or(now, |old| old.created_at),
            updated_at: now,
            hit_count: previous.map_or(1, |old| old.hit_count),
        };
        if let Some(row) = rows.iter_mut().find(|row| row.key == self.key) {
            *row = stored.clone();
        } else {
            rows.push(stored.clone());
        }
        set_list(changes, KEY_AGENT_MEMORIES, &rows)?;
        Ok(stored)
    }
}

impl MemoryStore {
    pub fn save_approved(
        &self,
        request: &MemoryWriteRequest,
        previous: Option<&MemoryEntry>,
    ) -> Result<MemoryEntry, &'static str> {
        let _guard = lock_recover(&self.lock);
        let snapshot = write_snapshot(
            &self.settings,
            request.tool.id(),
            KEY_PENDING_MEMORY_CONSENT_QUEUE,
        )?;
        let mut changes = SettingsBatch::default();
        let stored = request.prepare(&snapshot, previous, &mut changes)?;
        publish(&self.settings, &snapshot, &changes)?;
        Ok(stored)
    }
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

    /// The legacy helper creates a store proposal. Tool callers preserve their
    /// exact operation, source and previously displayed record via enqueue_request.
    pub fn enqueue(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
    ) -> Result<QueuedMemoryProposal, &'static str> {
        let req = MemoryWriteRequest {
            tool: MemoryWriteTool::Store,
            key: key.into(),
            content: content.into(),
            category,
            source: None,
        };
        let saved = MemoryStore::new(self.settings.clone()).get_all_memories();
        self.enqueue_request(&req, req.target(&saved))
    }

    pub fn enqueue_request(
        &self,
        request: &MemoryWriteRequest,
        previous: Option<&MemoryEntry>,
    ) -> Result<QueuedMemoryProposal, &'static str> {
        let _guard = lock_recover(&self.lock);
        let snapshot = write_snapshot(
            &self.settings,
            request.tool.id(),
            KEY_PENDING_MEMORY_CONSENT_QUEUE,
        )?;
        let saved: Vec<MemoryEntry> = read_list(&snapshot, KEY_AGENT_MEMORIES)?;
        request.check_target(&saved, previous)?;
        let mut items: Vec<QueuedMemoryProposal> =
            read_list(&snapshot, KEY_PENDING_MEMORY_CONSENT_QUEUE)?;
        let proposal = QueuedMemoryProposal {
            id: uuid::Uuid::new_v4().to_string(),
            key: request.key.clone(),
            content: request.content.clone(),
            category: request.category,
            source: request.source.clone(),
            tool: Some(request.tool.id().into()),
            previous: previous.cloned(),
            created_at_ms: now_epoch_ms(),
        };
        items.retain(|p| p.key != proposal.key);
        if items.len() >= MAX_MEMORY_ENTRIES {
            return Err("Review pending memory requests before queuing more.");
        }
        items.push(proposal.clone());
        let mut changes = SettingsBatch::default();
        set_list(&mut changes, KEY_PENDING_MEMORY_CONSENT_QUEUE, &items)?;
        publish(&self.settings, &snapshot, &changes)?;
        Ok(proposal)
    }

    pub fn list(&self) -> Vec<QueuedMemoryProposal> {
        let _guard = lock_recover(&self.lock);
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

    pub fn remove(&self, id: &str) -> bool {
        self.list()
            .iter()
            .find(|p| p.id == id)
            .is_some_and(|p| self.review(p, false).is_ok())
    }

    /// Save or dismiss precisely the displayed proposal. The queue, affected
    /// record and policy must still match at the single checked commit.
    pub fn review(
        &self,
        proposal: &QueuedMemoryProposal,
        approve: bool,
    ) -> Result<(), &'static str> {
        let _guard = lock_recover(&self.lock);
        let mut changes = SettingsBatch::default();
        let snapshot = if approve {
            let tool = match proposal.tool.as_deref() {
                None | Some("memory_store") => MemoryWriteTool::Store,
                Some("memory_learn") => MemoryWriteTool::Learn,
                _ => return Err("Unknown memory tool."),
            };
            let snapshot =
                write_snapshot(&self.settings, tool.id(), KEY_PENDING_MEMORY_CONSENT_QUEUE)?;
            let request = MemoryWriteRequest {
                tool,
                key: proposal.key.clone(),
                content: proposal.content.clone(),
                category: proposal.category,
                source: proposal.source.clone(),
            };
            request.prepare(&snapshot, proposal.previous.as_ref(), &mut changes)?;
            snapshot
        } else {
            self.settings
                .raw()
                .snapshot(&[KEY_PENDING_MEMORY_CONSENT_QUEUE.into()])
        };
        let mut items: Vec<QueuedMemoryProposal> =
            read_list(&snapshot, KEY_PENDING_MEMORY_CONSENT_QUEUE)?;
        if items.iter().filter(|p| p.id == proposal.id).count() != 1 {
            return Err(CHANGED);
        }
        let index = items.iter().position(|p| p == proposal).ok_or(CHANGED)?;
        items.remove(index);
        set_list(&mut changes, KEY_PENDING_MEMORY_CONSENT_QUEUE, &items)?;
        publish(&self.settings, &snapshot, &changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn memory_consent_soul_commit_requires_matching_text_and_enabled_policy() {
        use crate::settings::KEY_SOUL;
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = MemoryStore::new(settings.clone());
        settings.set_memory_writes_enabled(false);
        assert!(store.replace_soul_approved(None, "blocked").is_err());
        settings.set_memory_writes_enabled(true);
        settings.set_tool_enabled("update_soul", false);
        assert!(store.replace_soul_approved(None, "blocked").is_err());
        settings.set_tool_enabled("update_soul", true);
        store.replace_soul_approved(None, "first").unwrap();
        assert!(store.replace_soul_approved(None, "stale").is_err());
        assert_eq!(settings.get_string(KEY_SOUL).as_deref(), Some("first"));
    }

    #[test]
    fn memory_consent_review_rejects_stale_or_disabled_writes_but_allows_dismissal() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let queue = MemoryConsentQueueStore::new(settings.clone());
        let store = MemoryStore::new(settings.clone());
        let original = store.store("key", "old", MemoryCategory::General, None);
        let first = queue
            .enqueue("key", "one", MemoryCategory::General)
            .unwrap();
        let next = queue
            .enqueue("key", "two", MemoryCategory::Learning)
            .unwrap();
        assert!(queue.review(&first, true).is_err());
        assert!(queue.review(&first, false).is_err());
        assert_eq!(queue.list(), [next.clone()]);
        settings.set_tool_enabled("memory_store", false);
        assert!(queue.review(&next, true).is_err());
        assert_eq!(store.get_all_memories(), [original]);
        settings.set_tool_enabled("memory_store", true);
        let edited = store.update_content("key", "manual edit").unwrap();
        assert!(queue.review(&next, true).is_err());
        settings.set_memory_enabled(false);
        queue.review(&next, false).unwrap();
        assert!(queue.list().is_empty());
        assert_eq!(store.get_all_memories(), [edited]);
    }

    #[test]
    fn memory_consent_forget_also_drops_the_queued_copy_of_the_record() {
        for from_settings in [false, true] {
            let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
            let queue = MemoryConsentQueueStore::new(settings.clone());
            let store = MemoryStore::new(settings.clone());
            let original = store.store("key", "old", MemoryCategory::General, None);
            let pending = queue
                .enqueue("key", "new", MemoryCategory::General)
                .unwrap();
            let keep = queue
                .enqueue("other", "different", MemoryCategory::General)
                .unwrap();
            if from_settings {
                store
                    .change_record(&MemoryRecord::Saved(original), MemoryChange::Delete)
                    .unwrap();
            } else {
                assert!(store.forget("key"));
            }
            assert!(store.get_all_memories().is_empty());
            assert_eq!(queue.list(), [keep]);
            assert!(queue.review(&pending, true).is_err());
        }
    }

    #[test]
    fn memory_consent_legacy_queue_requires_store_permission_and_cannot_replace() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let queue = MemoryConsentQueueStore::new(settings.clone());
        let store = MemoryStore::new(settings.clone());
        let raw = r#"[{"id":"one","key":"test","content":"fixture","category":"GENERAL","createdAtMs":1}]"#;
        settings.set_pending_memory_consent_queue_json(raw);
        let row = queue.list().pop().unwrap();
        settings.set_tool_enabled("memory_store", false);
        assert!(queue.review(&row, true).is_err());
        assert_eq!(settings.pending_memory_consent_queue_json(), raw);
        settings.set_tool_enabled("memory_store", true);
        queue.review(&row, true).unwrap();
        assert!(queue.list().is_empty());
        assert_eq!(store.get_all_memories()[0].content, "fixture");
        let edited = store.update_content("test", "latest").unwrap();
        settings.set_pending_memory_consent_queue_json(raw);
        assert!(queue.review(&row, true).is_err());
        assert_eq!(store.get_all_memories(), [edited]);
    }

    #[test]
    fn memory_consent_corrupt_or_disabled_queue_stays_untouched() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let queue = MemoryConsentQueueStore::new(settings.clone());
        settings.set_pending_memory_consent_queue_json("unreadable");
        assert!(
            queue
                .enqueue("fixture", "synthetic", MemoryCategory::Learning)
                .is_err()
        );
        assert_eq!(settings.pending_memory_consent_queue_json(), "unreadable");
        settings.set_pending_memory_consent_queue_json("[]");
        settings.set_memory_enabled(false);
        assert!(
            queue
                .enqueue("fixture", "synthetic", MemoryCategory::Learning)
                .is_err()
        );
        assert!(queue.list().is_empty());
    }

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

    #[test]
    fn fts5_search_ranked_supports_stemming_evicted_archive_and_punctuation() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = MemoryStore::new(settings.clone());
        let log = DailyMemoryLogStore::new(settings.clone());

        // Seed 65 entries so early ones get evicted beyond MAX_MEMORY_ENTRIES (50).
        store.store(
            "early_compiler_note",
            "User prefers optimizing compiler builds with incremental caching",
            MemoryCategory::Preference,
            None,
        );
        for i in 0..64 {
            store.store(
                &format!("filler_{i}"),
                &format!("Unrelated filler memory number {i}"),
                MemoryCategory::General,
                None,
            );
        }
        assert!(store.get_evicted_memories().len() >= 14);
        log.append(
            "Benchmarked optimization runs across Windows workspaces",
            &["perf".into()],
            None,
        );

        // Porter stemmer: "optimized" matches "optimizing" (evicted) and "optimization" (daily).
        let res = store.search_ranked("optimized", true, true, true, None, 10);
        assert!(
            res.evicted_matches
                .iter()
                .any(|h| h.entry.key == "early_compiler_note"),
            "expected evicted memory match via Porter stemmer, got {:?}",
            res.evicted_matches
        );
        assert!(
            !res.daily_matches.is_empty(),
            "expected daily match via Porter stemmer"
        );

        // Punctuation and FTS5 reserved operators must never crash or fail.
        let tricky = store.search_ranked("compiler AND NOT (\"broken\" OR NEAR:*)", true, true, true, None, 5);
        assert!(
            tricky
                .evicted_matches
                .iter()
                .any(|h| h.entry.key == "early_compiler_note")
        );
    }

    #[test]
    fn fts5_search_ranked_works_on_encrypted_sqlcipher_db() {
        let dir = std::env::temp_dir().join(format!("gestu-fts-sqlcipher-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("conversations.db");
        let hex_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let db = Arc::new(ConversationStore::open(&db_path, hex_key).expect("open sqlcipher db"));
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = MemoryStore::with_db(settings, db.clone());
        store.store(
            "rust_target",
            "Always build Rust workspaces with locked dependencies",
            MemoryCategory::Preference,
            None,
        );
        let hits = store.search_ranked("building dependency", true, true, false, None, 5);
        assert!(
            hits.memories.iter().any(|h| h.entry.key == "rust_target"),
            "expected encrypted FTS5 hit, got {:?}",
            hits.memories
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fts5_daily_only_search_does_not_evict_active_memories_from_index() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = MemoryStore::new(settings.clone());
        let log = DailyMemoryLogStore::new(settings);
        store.store(
            "deploy_rule",
            "Always run automated verification before shipping",
            MemoryCategory::Preference,
            None,
        );
        log.append("Verified deployment pipeline", &["ci".into()], None);

        // First call requests ONLY daily logs.
        let daily_hits = store.search_ranked("ship", false, false, true, None, 5);
        assert!(daily_hits.daily_matches.is_empty());
        let daily_verify = store.search_ranked("verify", false, false, true, None, 5);
        assert_eq!(daily_verify.daily_matches.len(), 1);

        // Subsequent call requesting active memories must still hit FTS5 (Porter stem "ship" -> "shipping").
        let active_hits = store.search_ranked("ship", true, true, false, None, 5);
        assert!(
            active_hits
                .memories
                .iter()
                .any(|h| h.entry.key == "deploy_rule"),
            "daily-only search must not drop active memories from FTS5 index; got {:?}",
            active_hits.memories
        );
    }
}
