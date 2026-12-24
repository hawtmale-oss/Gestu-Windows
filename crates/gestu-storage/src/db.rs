use rusqlite::{Connection, OpenFlags, params};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

use crate::models::{Conversation, PersistedMessage, TerminalLine};

pub enum PairedChatEdit<'a> {
    Title(&'a str),
    Append(&'a str, &'a str),
    Message(usize, Option<&'a str>),
}

const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

#[derive(Debug, Error)]
pub enum DbError {
    #[error("SQLite/SQLCipher error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("database migration failed: {0}")]
    Migration(String),
}

// Poison-recovery lock helpers (house pattern from gestu-app `gates.rs` /
// `turn_runtime.rs`, mirrored exactly in semantics). Recovery is safe here:
// the SQLCipher connection is guarded by a single `Mutex` and every call site
// either runs one autocommit statement (WAL/SQLCipher rolls back a
// transaction interrupted by a panicking holder when its guard drops) or a
// short read-modify-write over `AppSettings` guarded by `Mutex<()>`.
// Poisoned therefore means "a holder panicked mid-statement", not corrupted
// ownership invariants: `into_inner()` hands the next caller the guard
// instead of wedging every later lock on a dead holder's panic.
pub(crate) fn lock_recover<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

// No `RwLock` in this crate yet; kept for parity with the gestu-app helpers.
#[allow(dead_code)]
pub(crate) fn read_recover<T>(r: &std::sync::RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match r.read() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

#[allow(dead_code)]
pub(crate) fn write_recover<T>(r: &std::sync::RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    match r.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Encrypted SQLCipher 4 conversation store matching `conversation.sq` schema (`user_version = 7`).
pub struct ConversationStore {
    pub(crate) conn: Mutex<Connection>,
    path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct MemoryFtsRow {
    pub kind: String,
    pub entry_id: String,
    pub key: String,
    pub content: String,
    pub tags: String,
}

#[derive(Debug, Clone)]
pub struct MemoryFtsHit {
    pub kind: String,
    pub entry_id: String,
    pub rank: f64,
}

/// Converts arbitrary natural-language input into a safe SQLite FTS5 prefix-OR query.
/// Strips punctuation and FTS5 reserved operators (`AND`, `OR`, `NOT`, `NEAR`) so user text
/// can never trigger an FTS5 syntax error.
pub fn sanitize_fts5_query(raw: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            let tok = std::mem::take(&mut current);
            let lower = tok.to_ascii_lowercase();
            if !matches!(lower.as_str(), "and" | "or" | "not" | "near")
                && !tokens.iter().any(|t| t.eq_ignore_ascii_case(&tok))
            {
                tokens.push(tok);
                if tokens.len() >= 16 {
                    break;
                }
            }
        }
    }
    if !current.is_empty() && tokens.len() < 16 {
        let lower = current.to_ascii_lowercase();
        if !matches!(lower.as_str(), "and" | "or" | "not" | "near")
            && !tokens.iter().any(|t| t.eq_ignore_ascii_case(&current))
        {
            tokens.push(current);
        }
    }
    tokens
        .into_iter()
        .map(|tok| format!("\"{}\"*", tok.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub fn ensure_memory_fts_table(conn: &Connection) -> Result<(), DbError> {
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
            kind UNINDEXED,
            entry_id UNINDEXED,
            key,
            content,
            tags,
            tokenize = 'porter unicode61'
        );",
    )?;
    Ok(())
}

pub fn sync_memory_fts_on_conn(conn: &Connection, rows: &[MemoryFtsRow]) -> Result<(), DbError> {
    ensure_memory_fts_table(conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM memory_fts", [])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO memory_fts (kind, entry_id, key, content, tags) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for row in rows {
            stmt.execute(params![
                row.kind,
                row.entry_id,
                row.key,
                row.content,
                row.tags
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn search_memory_fts_on_conn(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<MemoryFtsHit>, DbError> {
    let fts_query = sanitize_fts5_query(query);
    if fts_query.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT kind, entry_id, bm25(memory_fts, 0.0, 0.0, 2.0, 1.0, 1.5) AS score
         FROM memory_fts
         WHERE memory_fts MATCH ?1
         ORDER BY score ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![fts_query, limit as i64], |row| {
        Ok(MemoryFtsHit {
            kind: row.get(0)?,
            entry_id: row.get(1)?,
            rank: row.get(2)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

impl ConversationStore {
    /// Opens (or creates) an encrypted SQLCipher `conversations.db` using `hex_key` (64 hex chars).
    /// If `db_path` exists as plaintext SQLite (`"SQLite format 3\0"`), safely migrates it to
    /// SQLCipher AES-256 with integrity + row-count verification and retains a `.plaintext-backup-*`.
    pub fn open(db_path: &Path, hex_key: &str) -> Result<Self, DbError> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        if hex_key.len() != 64 || !hex_key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(DbError::Migration(
                "invalid SQLCipher hex key (expected 64 hex characters)".into(),
            ));
        }

        if db_path.exists() && is_plaintext_sqlite(db_path)? {
            migrate_plaintext_to_sqlcipher(db_path, hex_key)?;
        }

        let conn = open_sqlcipher_connection(db_path, hex_key)?;
        ensure_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path: db_path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn sync_memory_fts(&self, rows: &[MemoryFtsRow]) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        sync_memory_fts_on_conn(&conn, rows)
    }

    pub fn search_memory_fts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryFtsHit>, DbError> {
        let conn = lock_recover(&self.conn);
        search_memory_fts_on_conn(&conn, query, limit)
    }

    pub fn list_conversations(&self) -> Result<Vec<Conversation>, DbError> {
        let conn = lock_recover(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, title, type, createdAt, updatedAt, shellTranscriptJson, pinned, folderId, archived, pinnedNotes, projectId, worktreeId, workTaskId
             FROM conversationEntity
             ORDER BY pinned DESC, updatedAt DESC, createdAt DESC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (
                id,
                title,
                conv_type,
                created_at,
                updated_at,
                transcript_json,
                pinned_int,
                folder_id,
                archived_int,
                pinned_notes,
                project_id,
                worktree_id,
                work_task_id,
            ) = row?;
            let shell_transcript: Vec<TerminalLine> =
                serde_json::from_str(&transcript_json).unwrap_or_default();
            let messages = load_messages_for_id(&conn, &id)?;
            out.push(Conversation {
                id,
                messages,
                created_at,
                updated_at,
                title,
                r#type: conv_type,
                shell_transcript,
                pinned: pinned_int != 0,
                folder_id: folder_id.filter(|s| !s.trim().is_empty()),
                archived: archived_int != 0,
                pinned_notes,
                project_id: project_id.filter(|s| !s.trim().is_empty()),
                worktree_id: worktree_id.filter(|s| !s.trim().is_empty()),
                work_task_id: work_task_id.filter(|s| !s.trim().is_empty()),
            });
        }
        Ok(out)
    }

    pub fn get_conversation(&self, id: &str) -> Result<Option<Conversation>, DbError> {
        let conn = lock_recover(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, title, type, createdAt, updatedAt, shellTranscriptJson, pinned, folderId, archived, pinnedNotes, projectId, worktreeId, workTaskId
             FROM conversationEntity WHERE id = ?",
        )?;
        let mut rows = stmt.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let conv_id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let conv_type: String = row.get(2)?;
        let created_at: i64 = row.get(3)?;
        let updated_at: i64 = row.get(4)?;
        let transcript_json: String = row.get(5)?;
        let pinned_int: i64 = row.get(6)?;
        let folder_id: Option<String> = row.get(7)?;
        let archived_int: i64 = row.get(8)?;
        let pinned_notes: String = row.get(9)?;
        let project_id: Option<String> = row.get(10)?;
        let worktree_id: Option<String> = row.get(11)?;
        let work_task_id: Option<String> = row.get(12)?;
        let shell_transcript: Vec<TerminalLine> =
            serde_json::from_str(&transcript_json).unwrap_or_default();
        let messages = load_messages_for_id(&conn, &conv_id)?;
        Ok(Some(Conversation {
            id: conv_id,
            messages,
            created_at,
            updated_at,
            title,
            r#type: conv_type,
            shell_transcript,
            pinned: pinned_int != 0,
            folder_id: folder_id.filter(|s| !s.trim().is_empty()),
            archived: archived_int != 0,
            pinned_notes,
            project_id: project_id.filter(|s| !s.trim().is_empty()),
            worktree_id: worktree_id.filter(|s| !s.trim().is_empty()),
            work_task_id: work_task_id.filter(|s| !s.trim().is_empty()),
        }))
    }

    /// Import a batch atomically. A chat saved locally always owns its ID.
    pub(crate) fn insert_missing_chats(&self, chats: &[Conversation]) -> Result<usize, DbError> {
        let mut conn = lock_recover(&self.conn);
        let tx = conn.transaction()?;
        let mut added = 0;
        for chat in chats {
            let inserted = tx.execute(
                "INSERT INTO conversationEntity (id,title,type,createdAt,updatedAt,shellTranscriptJson,pinned,folderId,archived,pinnedNotes,projectId,worktreeId,workTaskId)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) ON CONFLICT(id) DO NOTHING",
                params![chat.id,chat.title,chat.r#type,chat.created_at,chat.updated_at,
                    serde_json::to_string(&chat.shell_transcript)?,chat.pinned,chat.folder_id,
                    chat.archived,chat.pinned_notes,chat.project_id,chat.worktree_id,chat.work_task_id],
            )?;
            if inserted == 0 {
                continue;
            }
            added += 1;
            let mut stmt = tx.prepare(
                "INSERT INTO messageEntity (conversationId,orderIndex,messageJson) VALUES (?1,?2,?3)",
            )?;
            for (i, message) in chat.messages.iter().enumerate() {
                stmt.execute(params![chat.id, i as i64, serde_json::to_string(message)?])?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    pub fn upsert_conversation(&self, conv: &Conversation) -> Result<(), DbError> {
        let mut conn = lock_recover(&self.conn);
        let tx = conn.transaction()?;
        let transcript_json = serde_json::to_string(&conv.shell_transcript)?;
        let pinned_int = if conv.pinned { 1i64 } else { 0i64 };
        let archived_int = if conv.archived { 1i64 } else { 0i64 };
        let folder_id = conv
            .folder_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let project_id = conv
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let worktree_id = conv
            .worktree_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let work_task_id = conv
            .work_task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        tx.execute(
            "INSERT OR REPLACE INTO conversationEntity (id, title, type, createdAt, updatedAt, shellTranscriptJson, pinned, folderId, archived, pinnedNotes, projectId, worktreeId, workTaskId)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                conv.id,
                conv.title,
                conv.r#type,
                conv.created_at,
                conv.updated_at,
                transcript_json,
                pinned_int,
                folder_id,
                archived_int,
                conv.pinned_notes,
                project_id,
                worktree_id,
                work_task_id,
            ],
        )?;
        tx.execute(
            "DELETE FROM messageEntity WHERE conversationId = ?1",
            params![conv.id],
        )?;
        {
            let mut insert_stmt = tx.prepare(
                "INSERT INTO messageEntity (conversationId, orderIndex, messageJson)
                 VALUES (?1, ?2, ?3)",
            )?;
            for (idx, msg) in conv.messages.iter().enumerate() {
                let msg_json = serde_json::to_string(msg)?;
                insert_stmt.execute(params![conv.id, idx as i64, msg_json])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Apply one phone edit to the exact chat seen by the merge layer. Do not
    /// rewrite the conversation, its local fields or unrelated message JSON.
    pub fn apply_paired_edit(
        &self,
        expected: &Conversation,
        edit: PairedChatEdit<'_>,
        now: i64,
    ) -> Result<bool, DbError> {
        let mut conn = lock_recover(&self.conn);
        let tx = conn.transaction()?;
        let chat = &expected.id;
        let eligible: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversationEntity
             WHERE id=?1 AND title=?2 AND type='chat' AND archived=0 AND createdAt=?3)",
            params![chat, expected.title, expected.created_at],
            |row| row.get(0),
        )?;
        if !eligible {
            return Ok(false);
        }
        let mut target = None;
        {
            // The normal history reader skips malformed rows. Reject those and
            // gaps here so an index can never refer to the wrong message.
            let mut q = tx.prepare(
                "SELECT orderIndex,messageJson FROM messageEntity WHERE conversationId=?1 ORDER BY orderIndex")?;
            let mut rows = q.query([chat])?;
            for (i, previous) in expected.messages.iter().enumerate() {
                let Some(row) = rows.next()? else {
                    return Ok(false);
                };
                let raw: String = row.get(1)?;
                if row.get::<_, i64>(0)? != i as i64
                    || serde_json::from_str::<PersistedMessage>(&raw)? != *previous
                {
                    return Ok(false);
                }
                if matches!(edit, PairedChatEdit::Message(idx, _) if idx == i) {
                    target = Some(raw);
                }
            }
            if rows.next()?.is_some() {
                return Ok(false);
            }
        }
        match edit {
            PairedChatEdit::Title(title) => {
                tx.execute(
                    "UPDATE conversationEntity SET title=?1 WHERE id=?2",
                    params![title, chat],
                )?;
            }
            PairedChatEdit::Append(id, text) => {
                if expected.messages.iter().any(|m| m.id == id) {
                    return Ok(false);
                }
                let raw = serde_json::json!({"id":id,"role":"user","content":text,"timestampEpochMs":now});
                tx.execute(
                    "INSERT INTO messageEntity (conversationId, orderIndex, messageJson)
                    VALUES (?1, ?2, ?3)",
                    params![chat, expected.messages.len() as i64, raw.to_string()],
                )?;
            }
            PairedChatEdit::Message(idx, text) => {
                let Some(raw) = target else {
                    return Ok(false);
                };
                let i = idx as i64;
                if let Some(text) = text {
                    let mut value: serde_json::Value = serde_json::from_str(&raw)?;
                    value["content"] = text.into();
                    tx.execute("UPDATE messageEntity SET messageJson=?1 WHERE conversationId=?2 AND orderIndex=?3",
                        params![value.to_string(),chat,i])?;
                } else {
                    tx.execute(
                        "DELETE FROM messageEntity WHERE conversationId=?1 AND orderIndex=?2",
                        params![chat, i],
                    )?;
                    // Move the tail through negative indices to avoid a
                    // transient collision on the composite primary key.
                    tx.execute("UPDATE messageEntity SET orderIndex=-orderIndex WHERE conversationId=?1 AND orderIndex>?2",params![chat,i])?;
                    tx.execute("UPDATE messageEntity SET orderIndex=-orderIndex-1 WHERE conversationId=?1 AND orderIndex<0",[chat])?;
                }
            }
        }
        tx.execute(
            "UPDATE conversationEntity SET updatedAt=?1 WHERE id=?2",
            params![now, chat],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn upsert_message(
        &self,
        conversation_id: &str,
        order_index: i64,
        msg: &PersistedMessage,
    ) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        let msg_json = serde_json::to_string(msg)?;
        conn.execute(
            "INSERT OR REPLACE INTO messageEntity (conversationId, orderIndex, messageJson)
             VALUES (?1, ?2, ?3)",
            params![conversation_id, order_index, msg_json],
        )?;
        Ok(())
    }

    pub fn delete_messages_from_index(
        &self,
        conversation_id: &str,
        from_index: i64,
    ) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        conn.execute(
            "DELETE FROM messageEntity WHERE conversationId = ?1 AND orderIndex >= ?2",
            params![conversation_id, from_index],
        )?;
        Ok(())
    }

    pub fn delete_conversation(&self, id: &str) -> Result<(), DbError> {
        let mut conn = lock_recover(&self.conn);
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM messageEntity WHERE conversationId = ?1",
            params![id],
        )?;
        tx.execute("DELETE FROM conversationEntity WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn rename_conversation(&self, id: &str, title: &str) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        conn.execute(
            "UPDATE conversationEntity SET title = ?1 WHERE id = ?2",
            params![title, id],
        )?;
        Ok(())
    }

    pub fn set_conversation_pinned(&self, id: &str, pinned: bool) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        let pinned_int = if pinned { 1i64 } else { 0i64 };
        conn.execute(
            "UPDATE conversationEntity SET pinned = ?1 WHERE id = ?2",
            params![pinned_int, id],
        )?;
        Ok(())
    }

    pub fn set_conversation_folder(
        &self,
        id: &str,
        folder_id: Option<&str>,
    ) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        let cleaned = folder_id.map(str::trim).filter(|s| !s.is_empty());
        conn.execute(
            "UPDATE conversationEntity SET folderId = ?1 WHERE id = ?2",
            params![cleaned, id],
        )?;
        Ok(())
    }

    pub fn set_conversation_archived(&self, id: &str, archived: bool) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        let archived_int = if archived { 1i64 } else { 0i64 };
        conn.execute(
            "UPDATE conversationEntity SET archived = ?1 WHERE id = ?2",
            params![archived_int, id],
        )?;
        Ok(())
    }

    pub fn get_pinned_notes(&self, id: &str) -> Result<String, DbError> {
        let conn = lock_recover(&self.conn);
        let mut stmt = conn.prepare("SELECT pinnedNotes FROM conversationEntity WHERE id = ?1")?;
        let mut rows = stmt.query([id])?;
        if let Some(row) = rows.next()? {
            Ok(row.get::<_, String>(0)?)
        } else {
            Ok(String::new())
        }
    }

    pub fn set_pinned_notes(&self, id: &str, notes: &str) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        conn.execute(
            "UPDATE conversationEntity SET pinnedNotes = ?1 WHERE id = ?2",
            params![notes, id],
        )?;
        Ok(())
    }

    pub fn search_conversations(&self, query: &str) -> Result<Vec<Conversation>, DbError> {
        let q = query.trim().to_lowercase();
        let all = self.list_conversations()?;
        if q.is_empty() {
            return Ok(all
                .into_iter()
                .filter(|c| c.r#type != Conversation::TYPE_HEARTBEAT)
                .collect());
        }
        Ok(all
            .into_iter()
            .filter(|c| {
                c.r#type != Conversation::TYPE_HEARTBEAT
                    && (c.title.to_lowercase().contains(&q)
                        || c.messages
                            .iter()
                            .any(|m| m.content.to_lowercase().contains(&q)))
            })
            .collect())
    }

    pub fn export_markdown(conv: &Conversation) -> String {
        let mut md = String::new();
        let title = if conv.title.trim().is_empty() {
            "Conversation"
        } else {
            conv.title.trim()
        };
        md.push_str("# ");
        md.push_str(title);
        md.push_str("\n\n");
        for msg in &conv.messages {
            let speaker = match msg.role.as_str() {
                "user" => "User",
                "tool" => "Tool",
                _ => "Gestu",
            };
            md.push_str("## ");
            md.push_str(speaker);
            if let Some(tname) = &msg.tool_name {
                md.push_str(" (`");
                md.push_str(tname);
                md.push_str("`)");
            }
            md.push_str("\n\n");
            if !msg.content.trim().is_empty() {
                md.push_str(&msg.content);
                md.push_str("\n\n");
            }
        }
        md
    }
}

fn load_messages_for_id(conn: &Connection, id: &str) -> Result<Vec<PersistedMessage>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT messageJson FROM messageEntity WHERE conversationId = ?1 ORDER BY orderIndex ASC",
    )?;
    let rows = stmt.query_map([id], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        let json_str = row?;
        if let Ok(msg) = serde_json::from_str::<PersistedMessage>(&json_str) {
            out.push(msg);
        }
    }
    Ok(out)
}

fn is_plaintext_sqlite(path: &Path) -> Result<bool, DbError> {
    let mut file = File::open(path)?;
    let mut buf = [0u8; 16];
    let n = file.read(&mut buf)?;
    if n == 0 {
        return Ok(false);
    }
    Ok(n == 16 && &buf == SQLITE_HEADER)
}

fn apply_sqlcipher_key(conn: &Connection, hex_key: &str) -> Result<(), DbError> {
    conn.execute_batch(&format!(
        "PRAGMA key = \"x'{hex_key}'\"; PRAGMA cipher_compatibility = 4;"
    ))?;
    Ok(())
}

fn open_sqlcipher_connection(path: &Path, hex_key: &str) -> Result<Connection, DbError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    apply_sqlcipher_key(&conn, hex_key)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -16000;
         PRAGMA temp_store = MEMORY;",
    )?;
    // Verify readability immediately so a wrong key fails closed.
    let _: i64 = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
    Ok(conn)
}

fn ensure_schema(conn: &Connection) -> Result<(), DbError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversationEntity (
            id TEXT NOT NULL PRIMARY KEY,
            title TEXT NOT NULL,
            type TEXT NOT NULL,
            createdAt INTEGER NOT NULL,
            updatedAt INTEGER NOT NULL,
            shellTranscriptJson TEXT NOT NULL,
            pinned INTEGER NOT NULL DEFAULT 0,
            folderId TEXT,
            archived INTEGER NOT NULL DEFAULT 0,
            pinnedNotes TEXT NOT NULL DEFAULT '',
            projectId TEXT,
            worktreeId TEXT,
            workTaskId TEXT
        );
        CREATE TABLE IF NOT EXISTS messageEntity (
            conversationId TEXT NOT NULL,
            orderIndex INTEGER NOT NULL,
            messageJson TEXT NOT NULL,
            PRIMARY KEY (conversationId, orderIndex)
        );
        CREATE TABLE IF NOT EXISTS projectEntity (
            id TEXT NOT NULL PRIMARY KEY,
            name TEXT NOT NULL,
            rootPath TEXT NOT NULL,
            remoteUrl TEXT,
            defaultBranch TEXT,
            createdAt INTEGER NOT NULL,
            updatedAt INTEGER NOT NULL,
            archived INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS worktreeEntity (
            id TEXT NOT NULL PRIMARY KEY,
            projectId TEXT NOT NULL,
            path TEXT NOT NULL,
            branch TEXT NOT NULL,
            baseRef TEXT,
            status TEXT NOT NULL DEFAULT 'active',
            createdAt INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS workTaskEntity (
            id TEXT NOT NULL PRIMARY KEY,
            projectId TEXT NOT NULL,
            worktreeId TEXT,
            title TEXT NOT NULL,
            prompt TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'queued',
            conversationId TEXT,
            safetyPreset TEXT,
            modelInstanceId TEXT,
            modelId TEXT,
            thinkingDepth TEXT,
            baseSha TEXT,
            prUrl TEXT,
            prNumber INTEGER,
            pushedAt INTEGER,
            createdAt INTEGER NOT NULL,
            updatedAt INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS reviewAnnotationEntity (
            id TEXT NOT NULL PRIMARY KEY,
            workTaskId TEXT NOT NULL,
            path TEXT,
            line INTEGER,
            side TEXT,
            body TEXT NOT NULL,
            resolved INTEGER NOT NULL DEFAULT 0,
            createdAt INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_worktreeEntity_projectId ON worktreeEntity (projectId);
        CREATE INDEX IF NOT EXISTS idx_worktreeEntity_status ON worktreeEntity (status);
        CREATE INDEX IF NOT EXISTS idx_workTaskEntity_projectId ON workTaskEntity (projectId);
        CREATE INDEX IF NOT EXISTS idx_workTaskEntity_worktreeId ON workTaskEntity (worktreeId);
        CREATE INDEX IF NOT EXISTS idx_workTaskEntity_status ON workTaskEntity (status);
        CREATE INDEX IF NOT EXISTS idx_workTaskEntity_conversationId ON workTaskEntity (conversationId);
        CREATE INDEX IF NOT EXISTS idx_reviewAnnotationEntity_workTaskId ON reviewAnnotationEntity (workTaskId);",
    )?;

    // Safe, idempotent migration for existing `user_version = 2` / `3` / `4` databases.
    let existing_cols: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(conversationEntity)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    if !existing_cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("pinned"))
    {
        conn.execute(
            "ALTER TABLE conversationEntity ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !existing_cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("folderId"))
    {
        conn.execute(
            "ALTER TABLE conversationEntity ADD COLUMN folderId TEXT",
            [],
        )?;
    }
    if !existing_cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("archived"))
    {
        conn.execute(
            "ALTER TABLE conversationEntity ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !existing_cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("pinnedNotes"))
    {
        conn.execute(
            "ALTER TABLE conversationEntity ADD COLUMN pinnedNotes TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !existing_cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("projectId"))
    {
        conn.execute(
            "ALTER TABLE conversationEntity ADD COLUMN projectId TEXT",
            [],
        )?;
    }
    if !existing_cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("worktreeId"))
    {
        conn.execute(
            "ALTER TABLE conversationEntity ADD COLUMN worktreeId TEXT",
            [],
        )?;
    }
    if !existing_cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("workTaskId"))
    {
        conn.execute(
            "ALTER TABLE conversationEntity ADD COLUMN workTaskId TEXT",
            [],
        )?;
    }

    // S13 (v6): pushedAt on workTaskEntity (fresh DBs already have it
    // from the CREATE above; v5 DBs gain it here).
    let task_cols: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(workTaskEntity)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    if !task_cols.iter().any(|c| c.eq_ignore_ascii_case("pushedAt")) {
        conn.execute("ALTER TABLE workTaskEntity ADD COLUMN pushedAt INTEGER", [])?;
    }

    // Conversation binding indexes must come after the ALTERs above: on an
    // upgraded DB the columns do not exist yet during the initial batch.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_conversationEntity_projectId ON conversationEntity (projectId);
         CREATE INDEX IF NOT EXISTS idx_conversationEntity_worktreeId ON conversationEntity (worktreeId);
         CREATE INDEX IF NOT EXISTS idx_conversationEntity_workTaskId ON conversationEntity (workTaskId);",
    )?;

    ensure_memory_fts_table(conn)?;

    conn.execute_batch("PRAGMA user_version = 7;")?;
    Ok(())
}

fn migrate_plaintext_to_sqlcipher(db_path: &Path, hex_key: &str) -> Result<(), DbError> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let temp_enc = db_path.with_file_name(format!(
        "{}.migrating.{stamp}.enc",
        db_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("conversations.db")
    ));
    let _ = fs::remove_file(&temp_enc);

    let (conv_count, msg_count) = {
        let plain = Connection::open(db_path)?;
        let _ = plain.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");

        let has_conv: i64 = plain.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='conversationEntity'",
            [],
            |r| r.get(0),
        )?;
        let has_msg: i64 = plain.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='messageEntity'",
            [],
            |r| r.get(0),
        )?;
        let cc: i64 = if has_conv > 0 {
            plain.query_row("SELECT count(*) FROM conversationEntity", [], |r| r.get(0))?
        } else {
            0
        };
        let mc: i64 = if has_msg > 0 {
            plain.query_row("SELECT count(*) FROM messageEntity", [], |r| r.get(0))?
        } else {
            0
        };

        let escaped_temp = temp_enc.to_string_lossy().replace('\'', "''");
        plain.execute_batch(&format!(
            "ATTACH DATABASE '{escaped_temp}' AS encrypted KEY \"x'{hex_key}'\";
             SELECT sqlcipher_export('encrypted');
             DETACH DATABASE encrypted;"
        ))?;
        (cc, mc)
    };

    // Verify encrypted export before touching original file.
    {
        let check = Connection::open(&temp_enc)?;
        apply_sqlcipher_key(&check, hex_key)?;
        let integrity: String = check.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if integrity != "ok" {
            let _ = fs::remove_file(&temp_enc);
            return Err(DbError::Migration(format!(
                "integrity_check failed: {integrity}"
            )));
        }
        if conv_count > 0 {
            let got_cc: i64 =
                check.query_row("SELECT count(*) FROM conversationEntity", [], |r| r.get(0))?;
            if got_cc != conv_count {
                let _ = fs::remove_file(&temp_enc);
                return Err(DbError::Migration(format!(
                    "conversation count mismatch: expected {conv_count}, got {got_cc}"
                )));
            }
        }
        if msg_count > 0 {
            let got_mc: i64 =
                check.query_row("SELECT count(*) FROM messageEntity", [], |r| r.get(0))?;
            if got_mc != msg_count {
                let _ = fs::remove_file(&temp_enc);
                return Err(DbError::Migration(format!(
                    "message count mismatch: expected {msg_count}, got {got_mc}"
                )));
            }
        }
    }

    // Preserve plaintext backup, clean WAL/SHM sidecars, then move encrypted DB into place.
    let backup = db_path.with_file_name(format!("conversations.db.plaintext-backup-{stamp}"));
    fs::rename(db_path, &backup)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db_path.to_string_lossy()));
        let _ = fs::remove_file(sidecar);
    }
    if let Err(err) = fs::rename(&temp_enc, db_path) {
        let _ = fs::rename(&backup, db_path);
        return Err(DbError::Io(err));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::lock_recover;
    use std::sync::{Arc, Mutex};

    #[test]
    fn lock_recover_returns_guard_after_holder_panics() {
        let mutex = Arc::new(Mutex::new(7));
        let holder = Arc::clone(&mutex);
        let joined = std::thread::spawn(move || {
            let _g = holder.lock().unwrap();
            panic!("simulated holder panic mid-statement");
        })
        .join();
        assert!(joined.is_err(), "holder thread must have panicked");
        assert!(mutex.lock().is_err(), "mutex must be poisoned");

        let mut guard = lock_recover(&mutex);
        assert_eq!(*guard, 7);
        *guard = 42;
        assert_eq!(*guard, 42);
    }
}
