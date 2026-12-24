//! Project-manager (PM) layer storage: projects, worktrees, work tasks
//! ("dispatches") and review annotations, persisted in the same encrypted
//! SQLCipher database as conversations (schema v5).
//!
//! All queries are targeted (`WHERE` on indexed columns + `ORDER BY
//! created_at`): no method materializes a whole table beyond the queried
//! set, so this layer does not worsen the whole-DB reload perf debt.

use rusqlite::{Connection, OptionalExtension, Row, params};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::db::{ConversationStore, DbError, lock_recover};
use crate::models::{
    Project, ReviewAnnotation, WorkTask, WorkTaskStatus, Worktree, WorktreeStatus,
};

const PROJECT_COLS: &str =
    "id, name, rootPath, remoteUrl, defaultBranch, createdAt, updatedAt, archived";
const WORKTREE_COLS: &str = "id, projectId, path, branch, baseRef, status, createdAt";
const WORK_TASK_COLS: &str = "id, projectId, worktreeId, title, prompt, status, conversationId, safetyPreset, modelInstanceId, modelId, thinkingDepth, baseSha, prUrl, prNumber, createdAt, updatedAt, pushedAt";
const ANNOTATION_COLS: &str = "id, workTaskId, path, line, side, body, resolved, createdAt";

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Trim an optional text value, treating blank as absent (`None`).
fn clean(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn opt_string(row: &Row<'_>, idx: usize) -> Result<Option<String>, rusqlite::Error> {
    let v: Option<String> = row.get(idx)?;
    Ok(v.filter(|s| !s.trim().is_empty()))
}

fn project_from_row(row: &Row<'_>) -> Result<Project, rusqlite::Error> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        root_path: row.get(2)?,
        remote_url: opt_string(row, 3)?,
        default_branch: opt_string(row, 4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
        archived: row.get::<_, i64>(7)? != 0,
    })
}

fn worktree_from_row(row: &Row<'_>) -> Result<Worktree, rusqlite::Error> {
    let status: String = row.get(5)?;
    Ok(Worktree {
        id: row.get(0)?,
        project_id: row.get(1)?,
        path: row.get(2)?,
        branch: row.get(3)?,
        base_ref: opt_string(row, 4)?,
        status: WorktreeStatus::from_name(&status),
        created_at: row.get(6)?,
    })
}

fn work_task_from_row(row: &Row<'_>) -> Result<WorkTask, rusqlite::Error> {
    let status: String = row.get(5)?;
    Ok(WorkTask {
        id: row.get(0)?,
        project_id: row.get(1)?,
        worktree_id: opt_string(row, 2)?,
        title: row.get(3)?,
        prompt: row.get(4)?,
        status: WorkTaskStatus::from_name(&status),
        conversation_id: opt_string(row, 6)?,
        safety_preset: opt_string(row, 7)?,
        model_instance_id: opt_string(row, 8)?,
        model_id: opt_string(row, 9)?,
        thinking_depth: opt_string(row, 10)?,
        base_sha: opt_string(row, 11)?,
        pr_url: opt_string(row, 12)?,
        pr_number: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        pushed_at: row.get(16)?,
    })
}

fn annotation_from_row(row: &Row<'_>) -> Result<ReviewAnnotation, rusqlite::Error> {
    Ok(ReviewAnnotation {
        id: row.get(0)?,
        work_task_id: row.get(1)?,
        path: opt_string(row, 2)?,
        line: row.get(3)?,
        side: opt_string(row, 4)?,
        body: row.get(5)?,
        resolved: row.get::<_, i64>(6)? != 0,
        created_at: row.get(7)?,
    })
}

impl ConversationStore {
    // -- Projects -----------------------------------------------------------

    pub fn create_project(&self, project: &Project) -> Result<Project, DbError> {
        let conn = lock_recover(&self.conn);
        insert_project(&conn, project)?;
        Ok(project.clone())
    }

    pub fn get_project(&self, id: &str) -> Result<Option<Project>, DbError> {
        let conn = lock_recover(&self.conn);
        let sql = format!("SELECT {PROJECT_COLS} FROM projectEntity WHERE id = ?1");
        let project = conn
            .query_row(&sql, params![id], project_from_row)
            .optional()?;
        Ok(project)
    }

    pub fn list_projects(&self, include_archived: bool) -> Result<Vec<Project>, DbError> {
        let conn = lock_recover(&self.conn);
        let sql = if include_archived {
            format!("SELECT {PROJECT_COLS} FROM projectEntity ORDER BY createdAt ASC, id ASC")
        } else {
            format!(
                "SELECT {PROJECT_COLS} FROM projectEntity WHERE archived = 0 ORDER BY createdAt ASC, id ASC"
            )
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], project_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Marks the project archived (soft delete). Returns `true` if a row matched.
    pub fn archive_project(&self, id: &str) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute(
            "UPDATE projectEntity SET archived = 1, updatedAt = ?1 WHERE id = ?2",
            params![now_epoch_ms(), id],
        )?;
        Ok(n > 0)
    }

    // -- Worktrees ----------------------------------------------------------

    pub fn create_worktree(&self, worktree: &Worktree) -> Result<Worktree, DbError> {
        let conn = lock_recover(&self.conn);
        conn.execute(
            "INSERT INTO worktreeEntity (id, projectId, path, branch, baseRef, status, createdAt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                worktree.id,
                worktree.project_id,
                worktree.path,
                worktree.branch,
                clean(worktree.base_ref.as_deref()),
                worktree.status.as_name(),
                worktree.created_at,
            ],
        )?;
        Ok(worktree.clone())
    }

    pub fn list_worktrees(&self, project_id: &str) -> Result<Vec<Worktree>, DbError> {
        let conn = lock_recover(&self.conn);
        let sql = format!(
            "SELECT {WORKTREE_COLS} FROM worktreeEntity WHERE projectId = ?1 ORDER BY createdAt ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project_id], worktree_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Returns `true` if a row matched.
    pub fn update_worktree_status(
        &self,
        id: &str,
        status: WorktreeStatus,
    ) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute(
            "UPDATE worktreeEntity SET status = ?1 WHERE id = ?2",
            params![status.as_name(), id],
        )?;
        Ok(n > 0)
    }

    // -- Work tasks ---------------------------------------------------------

    pub fn create_work_task(&self, task: &WorkTask) -> Result<WorkTask, DbError> {
        let conn = lock_recover(&self.conn);
        insert_work_task(&conn, task)?;
        Ok(task.clone())
    }

    /// Commit the relay receipt and job in one transaction. A lost ACK must
    /// return the previous task ID without spawning another run, even after
    /// restart or deletion of the original task. No prompts enter the receipt.
    pub fn create_relay_task(
        &self,
        device: &str,
        message: &str,
        task: &WorkTask,
    ) -> Result<Option<String>, DbError> {
        let mut conn = lock_recover(&self.conn);
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS relayTaskReceipt (
                device TEXT NOT NULL, message TEXT NOT NULL,
                taskId TEXT NOT NULL, receivedAt INTEGER NOT NULL,
                PRIMARY KEY(device, message)
            ) WITHOUT ROWID;",
        )?;
        if let Some(previous) = tx
            .query_row(
                "SELECT taskId FROM relayTaskReceipt WHERE device=?1 AND message=?2",
                params![device, message],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(Some(previous));
        }
        // Mailbox messages expire after seven days. Keep a day of margin.
        let now = now_epoch_ms();
        tx.execute(
            "DELETE FROM relayTaskReceipt WHERE receivedAt < ?1",
            params![now - 8 * 24 * 60 * 60 * 1000],
        )?;
        tx.execute(
            "INSERT INTO relayTaskReceipt (device,message,taskId,receivedAt) VALUES (?1,?2,?3,?4)",
            params![device, message, task.id, now],
        )?;
        insert_work_task(&tx, task)?;
        tx.commit()?;
        Ok(None)
    }

    pub fn get_work_task(&self, id: &str) -> Result<Option<WorkTask>, DbError> {
        let conn = lock_recover(&self.conn);
        let sql = format!("SELECT {WORK_TASK_COLS} FROM workTaskEntity WHERE id = ?1");
        let task = conn
            .query_row(&sql, params![id], work_task_from_row)
            .optional()?;
        Ok(task)
    }

    pub fn list_work_tasks(
        &self,
        project_id: &str,
        status: Option<WorkTaskStatus>,
    ) -> Result<Vec<WorkTask>, DbError> {
        let conn = lock_recover(&self.conn);
        let mut out = Vec::new();
        match status {
            Some(status) => {
                let sql = format!(
                    "SELECT {WORK_TASK_COLS} FROM workTaskEntity WHERE projectId = ?1 AND status = ?2 ORDER BY createdAt ASC, id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![project_id, status.as_name()], work_task_from_row)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let sql = format!(
                    "SELECT {WORK_TASK_COLS} FROM workTaskEntity WHERE projectId = ?1 ORDER BY createdAt ASC, id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![project_id], work_task_from_row)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Transition a task's status (and bump `updatedAt`). Returns `true` if a row matched.
    pub fn update_work_task_status(
        &self,
        id: &str,
        status: WorkTaskStatus,
    ) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute(
            "UPDATE workTaskEntity SET status = ?1, updatedAt = ?2 WHERE id = ?3",
            params![status.as_name(), now_epoch_ms(), id],
        )?;
        Ok(n > 0)
    }

    /// Deletes one task row. Returns `true` if a row matched.
    pub fn delete_work_task(&self, id: &str) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute("DELETE FROM workTaskEntity WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    /// Deletes one worktree row. Returns `true` if a row matched.
    pub fn delete_worktree(&self, id: &str) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute("DELETE FROM worktreeEntity WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    /// Deletes every review annotation for one task.
    pub fn delete_review_annotations_for_task(&self, task_id: &str) -> Result<(), DbError> {
        let conn = lock_recover(&self.conn);
        conn.execute(
            "DELETE FROM reviewAnnotationEntity WHERE workTaskId = ?1",
            params![task_id],
        )?;
        Ok(())
    }

    /// Overwrites the link fields (`conversationId`, `worktreeId`, `prUrl`,
    /// `prNumber`, `baseSha`); `None` clears the field. Blank strings are
    /// treated as `None`. Bumps `updatedAt`. Returns `true` if a row matched.
    #[allow(clippy::too_many_arguments)]
    pub fn update_work_task_links(
        &self,
        id: &str,
        conversation_id: Option<&str>,
        worktree_id: Option<&str>,
        pr_url: Option<&str>,
        pr_number: Option<i64>,
        base_sha: Option<&str>,
    ) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute(
            "UPDATE workTaskEntity SET conversationId = ?1, worktreeId = ?2, prUrl = ?3, prNumber = ?4, baseSha = ?5, updatedAt = ?6 WHERE id = ?7",
            params![
                clean(conversation_id),
                clean(worktree_id),
                clean(pr_url),
                pr_number,
                clean(base_sha),
                now_epoch_ms(),
                id,
            ],
        )?;
        Ok(n > 0)
    }

    /// Overwrites the routing fields (`safetyPreset`, `modelInstanceId`,
    /// `modelId`, `thinkingDepth`); `None` clears the field (inherit
    /// default). Blank strings are treated as `None`. Bumps `updatedAt`.
    /// Returns `true` if a row matched.
    pub fn update_work_task_routing(
        &self,
        id: &str,
        safety_preset: Option<&str>,
        model_instance_id: Option<&str>,
        model_id: Option<&str>,
        thinking_depth: Option<&str>,
    ) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute(
            "UPDATE workTaskEntity SET safetyPreset = ?1, modelInstanceId = ?2, modelId = ?3, thinkingDepth = ?4, updatedAt = ?5 WHERE id = ?6",
            params![
                clean(safety_preset),
                clean(model_instance_id),
                clean(model_id),
                clean(thinking_depth),
                now_epoch_ms(),
                id,
            ],
        )?;
        Ok(n > 0)
    }

    // -- Review annotations ---------------------------------------------------

    /// S13: record a successful git push timestamp (and bump `updatedAt`).
    pub fn mark_work_task_pushed(&self, id: &str, pushed_at: i64) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute(
            "UPDATE workTaskEntity SET pushedAt = ?1, updatedAt = ?2 WHERE id = ?3",
            params![pushed_at, now_epoch_ms(), id],
        )?;
        Ok(n > 0)
    }

    pub fn insert_annotation(
        &self,
        annotation: &ReviewAnnotation,
    ) -> Result<ReviewAnnotation, DbError> {
        let conn = lock_recover(&self.conn);
        conn.execute(
            "INSERT INTO reviewAnnotationEntity (id, workTaskId, path, line, side, body, resolved, createdAt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                annotation.id,
                annotation.work_task_id,
                clean(annotation.path.as_deref()),
                annotation.line,
                clean(annotation.side.as_deref()),
                annotation.body,
                if annotation.resolved { 1i64 } else { 0i64 },
                annotation.created_at,
            ],
        )?;
        Ok(annotation.clone())
    }

    pub fn list_annotations(
        &self,
        work_task_id: &str,
        include_resolved: bool,
    ) -> Result<Vec<ReviewAnnotation>, DbError> {
        let conn = lock_recover(&self.conn);
        let sql = if include_resolved {
            format!(
                "SELECT {ANNOTATION_COLS} FROM reviewAnnotationEntity WHERE workTaskId = ?1 ORDER BY createdAt ASC, id ASC"
            )
        } else {
            format!(
                "SELECT {ANNOTATION_COLS} FROM reviewAnnotationEntity WHERE workTaskId = ?1 AND resolved = 0 ORDER BY createdAt ASC, id ASC"
            )
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![work_task_id], annotation_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Marks the annotation resolved. Returns `true` if a row matched.
    pub fn resolve_annotation(&self, id: &str) -> Result<bool, DbError> {
        let conn = lock_recover(&self.conn);
        let n = conn.execute(
            "UPDATE reviewAnnotationEntity SET resolved = 1 WHERE id = ?",
            params![id],
        )?;
        Ok(n > 0)
    }
}

fn insert_project(conn: &Connection, project: &Project) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO projectEntity (id, name, rootPath, remoteUrl, defaultBranch, createdAt, updatedAt, archived)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            project.id,
            project.name,
            project.root_path,
            clean(project.remote_url.as_deref()),
            clean(project.default_branch.as_deref()),
            project.created_at,
            project.updated_at,
            if project.archived { 1i64 } else { 0i64 },
        ],
    )?;
    Ok(())
}

fn insert_work_task(conn: &Connection, task: &WorkTask) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO workTaskEntity (id, projectId, worktreeId, title, prompt, status, conversationId, safetyPreset, modelInstanceId, modelId, thinkingDepth, baseSha, prUrl, prNumber, createdAt, updatedAt, pushedAt)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            task.id,
            task.project_id,
            clean(task.worktree_id.as_deref()),
            task.title,
            task.prompt,
            task.status.as_name(),
            clean(task.conversation_id.as_deref()),
            clean(task.safety_preset.as_deref()),
            clean(task.model_instance_id.as_deref()),
            clean(task.model_id.as_deref()),
            clean(task.thinking_depth.as_deref()),
            clean(task.base_sha.as_deref()),
            clean(task.pr_url.as_deref()),
            task.pr_number,
            task.created_at,
            task.updated_at,
            task.pushed_at,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Conversation;
    use rusqlite::{Connection, params};
    use std::path::PathBuf;

    const HEX_KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fresh_store(name: &str) -> (PathBuf, ConversationStore) {
        let dir = temp_dir(name);
        let db_path = dir.join("conversations.db");
        let store = ConversationStore::open(&db_path, HEX_KEY).expect("open fresh v5 store");
        (dir, store)
    }

    fn user_version(store: &ConversationStore) -> i64 {
        let conn = store.conn.lock().unwrap();
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    fn table_exists(store: &ConversationStore, name: &str) -> bool {
        let conn = store.conn.lock().unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                params![name],
                |r| r.get(0),
            )
            .unwrap();
        n > 0
    }

    fn conversation_columns(store: &ConversationStore) -> Vec<String> {
        let conn = store.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("PRAGMA table_info(conversationEntity)")
            .unwrap();
        let rows = stmt.query_map([], |row| row.get::<_, String>(1)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    }

    fn sample_project(id: &str, created_at: i64) -> Project {
        Project {
            id: id.into(),
            name: format!("Project {id}"),
            root_path: r"C:\repos\demo".into(),
            remote_url: Some("https://github.com/example/demo.git".into()),
            default_branch: Some("main".into()),
            created_at,
            updated_at: created_at,
            archived: false,
        }
    }

    fn sample_worktree(id: &str, project_id: &str, created_at: i64) -> Worktree {
        Worktree {
            id: id.into(),
            project_id: project_id.into(),
            path: r"C:\repos\demo-wt1".into(),
            branch: "gestu/task-1".into(),
            base_ref: Some("main".into()),
            status: WorktreeStatus::Active,
            created_at,
        }
    }

    fn sample_task(id: &str, project_id: &str, created_at: i64) -> WorkTask {
        WorkTask {
            id: id.into(),
            project_id: project_id.into(),
            worktree_id: None,
            title: format!("Task {id}"),
            prompt: "Do the thing".into(),
            status: WorkTaskStatus::Queued,
            conversation_id: None,
            safety_preset: None,
            model_instance_id: None,
            model_id: None,
            thinking_depth: None,
            base_sha: None,
            pr_url: None,
            pr_number: None,
            pushed_at: None,
            created_at,
            updated_at: created_at,
        }
    }

    #[test]
    fn fresh_db_creates_v5_schema() {
        let (dir, store) = fresh_store("gestu-pm-fresh-v5");
        assert_eq!(user_version(&store), 7);
        for table in [
            "conversationEntity",
            "messageEntity",
            "projectEntity",
            "worktreeEntity",
            "workTaskEntity",
            "reviewAnnotationEntity",
        ] {
            assert!(table_exists(&store, table), "missing table {table}");
        }
        let cols = conversation_columns(&store);
        for col in ["projectId", "worktreeId", "workTaskId"] {
            assert!(cols.iter().any(|c| c == col), "missing column {col}");
        }
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v5_db_upgrades_to_v6_preserving_task_and_adding_pushed_at() {
        let (dir, store) = fresh_store("gestu-pm-v5-to-v6");
        let project = sample_project("p1", 100);
        store.create_project(&project).unwrap();
        let task = sample_task("t1", "p1", 200);
        store.create_work_task(&task).unwrap();
        assert!(store.mark_work_task_pushed("t1", 999).unwrap());
        // Downgrade to the v5 shape, then reopen through the store.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("ALTER TABLE workTaskEntity DROP COLUMN pushedAt", [])
                .unwrap();
            conn.execute_batch("PRAGMA user_version = 5;").unwrap();
        }
        drop(store);
        let db_path = dir.join("conversations.db");
        let store = ConversationStore::open(&db_path, HEX_KEY).expect("open & migrate v5->v6");
        assert_eq!(user_version(&store), 7);
        let reopened = store.get_work_task("t1").unwrap().expect("task preserved");
        assert_eq!(reopened.pushed_at, None);
        assert!(store.mark_work_task_pushed("t1", 1234).unwrap());
        let again = store.get_work_task("t1").unwrap().expect("task after push");
        assert_eq!(again.pushed_at, Some(1234));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v4_fixture_upgrades_to_v5_preserving_conversation() {
        let dir = temp_dir("gestu-pm-v4-to-v5");
        let db_path = dir.join("conversations.db");
        let hex_key = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        // Build an encrypted v4-shaped DB: v4 conversationEntity only, seeded row.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(&format!(
                "PRAGMA key = \"x'{hex_key}'\";
                 PRAGMA cipher_compatibility = 4;
                 CREATE TABLE conversationEntity (
                     id TEXT NOT NULL PRIMARY KEY,
                     title TEXT NOT NULL,
                     type TEXT NOT NULL,
                     createdAt INTEGER NOT NULL,
                     updatedAt INTEGER NOT NULL,
                     shellTranscriptJson TEXT NOT NULL,
                     pinned INTEGER NOT NULL DEFAULT 0,
                     folderId TEXT,
                     archived INTEGER NOT NULL DEFAULT 0,
                     pinnedNotes TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE messageEntity (
                     conversationId TEXT NOT NULL,
                     orderIndex INTEGER NOT NULL,
                     messageJson TEXT NOT NULL,
                     PRIMARY KEY (conversationId, orderIndex)
                 );
                 PRAGMA user_version = 4;"
            ))
            .unwrap();
            conn.execute(
                "INSERT INTO conversationEntity (id, title, type, createdAt, updatedAt, shellTranscriptJson, pinned, folderId, archived, pinnedNotes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params!["c1", "V4 Chat", "chat", 100i64, 200i64, "[]", 1i64, "f1", 0i64, "notes"],
            )
            .unwrap();
        }

        let store = ConversationStore::open(&db_path, hex_key).expect("open & migrate v4->v5");
        assert_eq!(user_version(&store), 7);
        assert!(table_exists(&store, "projectEntity"));
        assert!(table_exists(&store, "workTaskEntity"));

        let c1 = store.get_conversation("c1").unwrap().expect("c1 intact");
        assert_eq!(c1.title, "V4 Chat");
        assert!(c1.pinned);
        assert_eq!(c1.folder_id.as_deref(), Some("f1"));
        assert_eq!(c1.pinned_notes, "notes");
        assert_eq!(c1.project_id, None);
        assert_eq!(c1.worktree_id, None);
        assert_eq!(c1.work_task_id, None);

        // Idempotent reopen stays v6 and intact.
        drop(store);
        let reopened = ConversationStore::open(&db_path, hex_key).expect("reopen v6");
        assert_eq!(user_version(&reopened), 7);
        assert_eq!(
            reopened.get_conversation("c1").unwrap().unwrap().title,
            "V4 Chat"
        );
        assert!(reopened.list_projects(true).unwrap().is_empty());

        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relay_task_delivery_survives_restart_and_rollback() {
        let (dir, db) = fresh_store("gestu-relay-dedupe");
        db.create_project(&sample_project("p1", 10)).unwrap();
        let task = sample_task("first", "p1", 11);
        let retry = sample_task("repeat", "p1", 12);
        assert_eq!(
            db.create_relay_task("phone-a", "msg1", &task).unwrap(),
            None
        );
        assert_eq!(
            db.create_relay_task("phone-a", "msg1", &retry)
                .unwrap()
                .as_deref(),
            Some("first")
        );
        drop(db);
        let db = ConversationStore::open(&dir.join("conversations.db"), HEX_KEY).unwrap();
        assert_eq!(
            db.create_relay_task("phone-a", "msg1", &retry)
                .unwrap()
                .as_deref(),
            Some("first")
        );
        assert!(db.get_work_task("repeat").unwrap().is_none());
        assert!(db.create_relay_task("phone-b", "msg1", &task).is_err());
        assert_eq!(
            db.create_relay_task("phone-b", "msg1", &retry).unwrap(),
            None
        );
        db.delete_work_task("first").unwrap();
        assert_eq!(
            db.create_relay_task("phone-a", "msg1", &task)
                .unwrap()
                .as_deref(),
            Some("first")
        );
        assert!(db.get_work_task("first").unwrap().is_none());
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn project_worktree_task_crud_round_trip() {
        let (dir, store) = fresh_store("gestu-pm-crud");

        store.create_project(&sample_project("p1", 1000)).unwrap();
        store.create_project(&sample_project("p2", 2000)).unwrap();
        let p1 = store.get_project("p1").unwrap().expect("p1 exists");
        assert_eq!(p1.name, "Project p1");
        assert_eq!(p1.root_path, r"C:\repos\demo");
        assert_eq!(
            p1.remote_url.as_deref(),
            Some("https://github.com/example/demo.git")
        );
        assert_eq!(p1.default_branch.as_deref(), Some("main"));
        assert!(!p1.archived);
        assert!(store.get_project("missing").unwrap().is_none());

        let all = store.list_projects(false).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "p1");
        assert_eq!(all[1].id, "p2");

        // Worktrees
        store
            .create_worktree(&sample_worktree("w1", "p1", 1100))
            .unwrap();
        store
            .create_worktree(&sample_worktree("w2", "p1", 1200))
            .unwrap();
        let wts = store.list_worktrees("p1").unwrap();
        assert_eq!(wts.len(), 2);
        assert_eq!(wts[0].branch, "gestu/task-1");
        assert_eq!(wts[0].status, WorktreeStatus::Active);
        assert!(store.list_worktrees("p2").unwrap().is_empty());
        assert!(
            store
                .update_worktree_status("w1", WorktreeStatus::Missing)
                .unwrap()
        );
        assert!(
            !store
                .update_worktree_status("missing", WorktreeStatus::Merged)
                .unwrap()
        );
        let wts = store.list_worktrees("p1").unwrap();
        assert_eq!(wts[0].status, WorktreeStatus::Missing);
        assert_eq!(wts[1].status, WorktreeStatus::Active);

        // Work tasks
        let mut t1 = sample_task("t1", "p1", 1300);
        t1.worktree_id = Some("w1".into());
        store.create_work_task(&t1).unwrap();
        store
            .create_work_task(&sample_task("t2", "p1", 1400))
            .unwrap();
        store
            .create_work_task(&sample_task("t3", "p2", 1500))
            .unwrap();

        let got = store.get_work_task("t1").unwrap().expect("t1 exists");
        assert_eq!(got.worktree_id.as_deref(), Some("w1"));
        assert_eq!(got.status, WorkTaskStatus::Queued);
        assert_eq!(got.safety_preset, None);

        let tasks = store.list_work_tasks("p1", None).unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, "t1");
        assert!(
            store
                .list_work_tasks("p1", Some(WorkTaskStatus::Running))
                .unwrap()
                .is_empty()
        );

        assert!(
            store
                .update_work_task_status("t1", WorkTaskStatus::Running)
                .unwrap()
        );
        assert!(
            !store
                .update_work_task_status("missing", WorkTaskStatus::Done)
                .unwrap()
        );
        let running = store
            .list_work_tasks("p1", Some(WorkTaskStatus::Running))
            .unwrap();
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].id, "t1");
        assert!(running[0].updated_at >= 1300);

        // Links: conversation + PR
        assert!(
            store
                .update_work_task_links(
                    "t1",
                    Some("c1"),
                    Some("w1"),
                    Some("https://github.com/example/demo/pull/7"),
                    Some(7),
                    Some("abc123"),
                )
                .unwrap()
        );
        let linked = store.get_work_task("t1").unwrap().unwrap();
        assert_eq!(linked.conversation_id.as_deref(), Some("c1"));
        assert_eq!(linked.worktree_id.as_deref(), Some("w1"));
        assert_eq!(
            linked.pr_url.as_deref(),
            Some("https://github.com/example/demo/pull/7")
        );
        assert_eq!(linked.pr_number, Some(7));
        assert_eq!(linked.base_sha.as_deref(), Some("abc123"));

        // Routing: preset / model fields, blank clears t2 safety preset is None already
        assert!(
            store
                .update_work_task_routing(
                    "t1",
                    Some("safe"),
                    Some("inst-1"),
                    Some("m-1"),
                    Some("deep")
                )
                .unwrap()
        );
        let routed = store.get_work_task("t1").unwrap().unwrap();
        assert_eq!(routed.safety_preset.as_deref(), Some("safe"));
        assert_eq!(routed.model_instance_id.as_deref(), Some("inst-1"));
        assert_eq!(routed.model_id.as_deref(), Some("m-1"));
        assert_eq!(routed.thinking_depth.as_deref(), Some("deep"));
        // Blank clears back to None.
        assert!(
            store
                .update_work_task_routing("t1", Some("  "), None, Some("m-2"), None)
                .unwrap()
        );
        let cleared = store.get_work_task("t1").unwrap().unwrap();
        assert_eq!(cleared.safety_preset, None);
        assert_eq!(cleared.model_instance_id, None);
        assert_eq!(cleared.model_id.as_deref(), Some("m-2"));

        // Status transition to review and back via changes-requested
        assert!(
            store
                .update_work_task_status("t2", WorkTaskStatus::AwaitingReview)
                .unwrap()
        );
        assert!(
            store
                .update_work_task_status("t2", WorkTaskStatus::ChangesRequested)
                .unwrap()
        );
        assert_eq!(
            store.get_work_task("t2").unwrap().unwrap().status,
            WorkTaskStatus::ChangesRequested
        );

        // Archive filters
        assert!(store.archive_project("p2").unwrap());
        assert!(!store.archive_project("missing").unwrap());
        assert_eq!(store.list_projects(false).unwrap().len(), 1);
        let with_archived = store.list_projects(true).unwrap();
        assert_eq!(with_archived.len(), 2);
        assert!(
            with_archived
                .iter()
                .find(|p| p.id == "p2")
                .unwrap()
                .archived
        );
        assert!(store.get_project("p2").unwrap().unwrap().archived);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn annotation_insert_list_resolve_round_trip() {
        let (dir, store) = fresh_store("gestu-pm-annotations");
        store.create_project(&sample_project("p1", 1000)).unwrap();
        store
            .create_work_task(&sample_task("t1", "p1", 1100))
            .unwrap();
        store
            .create_work_task(&sample_task("t2", "p1", 1200))
            .unwrap();

        let a1 = ReviewAnnotation {
            id: "a1".into(),
            work_task_id: "t1".into(),
            path: Some("src/main.rs".into()),
            line: Some(42),
            side: Some("right".into()),
            body: "Please rename this".into(),
            resolved: false,
            created_at: 2000,
        };
        let a2 = ReviewAnnotation {
            id: "a2".into(),
            work_task_id: "t1".into(),
            path: None,
            line: None,
            side: None,
            body: "General note".into(),
            resolved: true,
            created_at: 2100,
        };
        store.insert_annotation(&a1).unwrap();
        store.insert_annotation(&a2).unwrap();
        store
            .insert_annotation(&ReviewAnnotation {
                id: "a3".into(),
                work_task_id: "t2".into(),
                path: Some("src/lib.rs".into()),
                line: Some(1),
                side: None,
                body: "Other task note".into(),
                resolved: false,
                created_at: 2200,
            })
            .unwrap();

        let open = store.list_annotations("t1", false).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, "a1");
        assert_eq!(open[0].path.as_deref(), Some("src/main.rs"));
        assert_eq!(open[0].line, Some(42));
        assert_eq!(open[0].side.as_deref(), Some("right"));
        assert_eq!(open[0].created_at, 2000);
        assert!(!open[0].resolved);

        let all = store.list_annotations("t1", true).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[1].resolved);

        assert!(store.resolve_annotation("a1").unwrap());
        assert!(!store.resolve_annotation("missing").unwrap());
        assert!(store.list_annotations("t1", false).unwrap().is_empty());
        assert_eq!(store.list_annotations("t1", true).unwrap().len(), 2);
        // Other task unaffected.
        assert_eq!(store.list_annotations("t2", false).unwrap().len(), 1);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conversation_pm_binding_round_trip_preserved_on_upsert() {
        let (dir, store) = fresh_store("gestu-pm-conv-binding");
        store.create_project(&sample_project("p1", 1000)).unwrap();
        store
            .create_worktree(&sample_worktree("w1", "p1", 1100))
            .unwrap();
        store
            .create_work_task(&sample_task("t1", "p1", 1200))
            .unwrap();

        let mut conv = Conversation::new("c1", "Bound chat", 3000);
        conv.project_id = Some("p1".into());
        conv.worktree_id = Some("w1".into());
        conv.work_task_id = Some("t1".into());
        store.upsert_conversation(&conv).unwrap();

        let got = store.get_conversation("c1").unwrap().expect("c1 exists");
        assert_eq!(got.project_id.as_deref(), Some("p1"));
        assert_eq!(got.worktree_id.as_deref(), Some("w1"));
        assert_eq!(got.work_task_id.as_deref(), Some("t1"));

        // Re-upsert (e.g. after a title change via the loaded copy) must not drop bindings.
        let mut again = got;
        again.title = "Bound chat (renamed)".into();
        store.upsert_conversation(&again).unwrap();
        let got2 = store.get_conversation("c1").unwrap().unwrap();
        assert_eq!(got2.title, "Bound chat (renamed)");
        assert_eq!(got2.project_id.as_deref(), Some("p1"));
        assert_eq!(got2.worktree_id.as_deref(), Some("w1"));
        assert_eq!(got2.work_task_id.as_deref(), Some("t1"));

        // list_conversations carries them too.
        let list = store.list_conversations().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].work_task_id.as_deref(), Some("t1"));

        // Unbound conversation round-trips as None.
        let plain = Conversation::new("c2", "Plain", 3100);
        store.upsert_conversation(&plain).unwrap();
        let plain_got = store.get_conversation("c2").unwrap().unwrap();
        assert_eq!(plain_got.project_id, None);
        assert_eq!(plain_got.worktree_id, None);
        assert_eq!(plain_got.work_task_id, None);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pm_status_enums_serde_and_from_name_fallbacks() {
        assert_eq!(WorktreeStatus::from_name("garbage"), WorktreeStatus::Active);
        assert_eq!(WorktreeStatus::from_name(""), WorktreeStatus::Active);
        assert_eq!(WorkTaskStatus::from_name("garbage"), WorkTaskStatus::Queued);
        assert_eq!(WorkTaskStatus::from_name(""), WorkTaskStatus::Queued);
        for s in WorktreeStatus::ALL.iter().copied() {
            assert_eq!(WorktreeStatus::from_name(s.as_name()), s);
            assert_eq!(
                serde_json::from_str::<WorktreeStatus>(&serde_json::to_string(&s).unwrap())
                    .unwrap(),
                s
            );
        }
        for s in WorkTaskStatus::ALL.iter().copied() {
            assert_eq!(WorkTaskStatus::from_name(s.as_name()), s);
            assert_eq!(
                serde_json::from_str::<WorkTaskStatus>(&serde_json::to_string(&s).unwrap())
                    .unwrap(),
                s
            );
        }
        assert_eq!(
            serde_json::to_string(&WorkTaskStatus::AwaitingReview).unwrap(),
            "\"awaiting_review\""
        );
        assert_eq!(
            serde_json::to_string(&WorkTaskStatus::ChangesRequested).unwrap(),
            "\"changes_requested\""
        );
        // Dispatch alias is usable as WorkTask.
        let alias_check: crate::models::Dispatch = sample_task("t9", "p1", 1);
        assert_eq!(alias_check.id, "t9");
    }
}
