use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use gestu_llm::{compaction::ToolResultPruner, engine::TOOL_REQUEST};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const MAX_TOOL_RESULT_CHARS: usize = 400_000;
pub const MAX_STORED_RESULTS: usize = 64;
pub const TOOL_RESULT_SPILL_THRESHOLD_CHARS: usize = 16_000;
pub const DEFAULT_READ_RESULT_LENGTH: usize = 6_000;
pub const MAX_READ_RESULT_LENGTH: usize = 12_000;
const MAX_GREP_LINES: usize = 60;
const MAX_GREP_LINE_CHARS: usize = 300;
const MAX_SHELL_CHARS: usize = 8 * 1024 * 1024 + 512;
// Every page can be served from at most two complete UTF-8 blocks.
const BLOCK_CHARS: usize = 16_384;
const MAX_HEADER_BYTES: u64 = 8_192;
const TTL: Duration = Duration::from_secs(3600);
// File modification times can coincide on Windows. Store a strictly increasing
// insertion stamp under the same lock that serializes writers across conversations.
static WRITE_LOCK: Mutex<u64> = Mutex::new(0);

fn insertion_stamp(path: &Path) -> Option<u64> {
    let mut first = String::new();
    BufReader::new(File::open(path).ok()?)
        .take(MAX_HEADER_BYTES)
        .read_line(&mut first)
        .ok()?;
    serde_json::from_str::<Value>(&first).ok()?["insertion"].as_u64()
}

/// Budget before model-side compaction. Reserve enough room for the JSON envelope.
pub(crate) fn model_limit(tool: &str) -> usize {
    TOOL_REQUEST
        .try_with(|&(local, iteration)| {
            if local {
                ToolResultPruner::local_result_limit(tool, iteration)
            } else {
                TOOL_RESULT_SPILL_THRESHOLD_CHARS
            }
        })
        .unwrap_or(TOOL_RESULT_SPILL_THRESHOLD_CHARS)
}

// Supplied by registry dispatch only. Never infer permissions from model
// arguments or fields in a tool's untrusted JSON body.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum Origin {
    Builtin(String),
    Mcp {
        tool: String,
        server: Option<crate::registry::McpRegistration>,
        name: String,
        requires_confirmation: bool,
    },
}

impl Origin {
    pub(crate) fn mcp(tool: &crate::registry::DynamicTool) -> Self {
        Self::Mcp {
            tool: tool.id.clone(),
            server: tool.server.clone(),
            name: tool.server_name.clone(),
            requires_confirmation: tool.require_confirmation,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Builtin(id) | Self::Mcp { tool: id, .. } => id,
        }
    }
}

tokio::task_local! {
    pub(crate) static READABLE_ORIGINS: std::collections::HashSet<Origin>;
}

fn status(value: &Value, succeeded: bool) -> Value {
    let mut out = json!({"success":succeeded});
    for key in [
        "status",
        "exit_code",
        "exitCode",
        "isError",
        "error",
        "timed_out",
        "stdout_truncated",
        "stderr_truncated",
        "stdout_capture_capped",
        "stderr_capture_capped",
        "stdout_id",
        "stderr_id",
        "window_id",
        "snapshot_id",
        "window_title",
        "control_count",
        "window_count",
        "frame_id",
        "_inline_image_path",
    ] {
        if let Some(v) = value.get(key) {
            let v = match v {
                Value::String(s) => Value::String(ToolResultPruner::prune_str(s, 240)),
                _ if v.is_boolean() || v.is_number() || v.is_null() => v.clone(),
                _ => Value::String(ToolResultPruner::prune_str(&v.to_string(), 240)),
            };
            if out.to_string().chars().count() + v.to_string().chars().count() < 800 {
                out[key] = v;
            }
        }
    }
    out
}

/// Count JSON escapes before slicing. The next offset always advances by actual
/// Unicode scalars delivered, including when backslashes double in the wire format.
pub(crate) fn bounded_text(text: &str, max_chars: usize, mut budget: usize) -> String {
    text.chars()
        .take(max_chars)
        .take_while(|c| {
            let cost = match *c {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                _ => 1,
            };
            if budget < cost {
                return false;
            }
            budget -= cost;
            true
        })
        .collect()
}

pub(crate) struct ResultRef {
    pub id: String,
    pub original_chars: usize,
    stored_chars: usize,
}

pub struct StoredToolResult {
    block_start: usize,
    pub content: String,
    pub original_chars: usize,
    pub path: PathBuf,
    source: Value,
    stored_chars: usize,
}

/// Call IDs are provider-controlled and often reused. Only a generated ID paired
/// with the current conversation can address a spill. No fallback to legacy files.
pub struct ToolResultStore {
    dir: PathBuf,
    conversation: Option<String>,
}

impl ToolResultStore {
    pub fn new(data_dir: &Path, conversation: Option<&str>) -> Self {
        Self {
            dir: data_dir.join("tool_results"),
            conversation: conversation
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
        }
    }

    pub fn sanitize_id(id: &str) -> Option<&str> {
        (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
    }

    fn path_for(&self, id: &str) -> Option<PathBuf> {
        let conversation = self.conversation.as_deref()?;
        let digest = Sha256::new()
            .chain_update(conversation)
            .chain_update(Self::sanitize_id(id)?)
            .finalize();
        Some(self.dir.join(format!("{digest:x}.gtr")))
    }

    fn prune(&self) -> Option<()> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.dir).ok()? {
            let path = entry.ok()?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("gtr")
                || !path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| {
                        name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
                    })
            {
                continue;
            }
            let meta = path.symlink_metadata().ok()?;
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().ok()?;
            if modified.elapsed().is_ok_and(|age| age < TTL) {
                files.push((modified, path));
            } else {
                fs::remove_file(path).ok()?;
            }
        }
        files.sort_unstable();
        let excess = files.len().saturating_sub(MAX_STORED_RESULTS - 1);
        // Only open headers when the eviction boundary falls inside a tie.
        // Legacy entries lack a stamp and sort before newer ones.
        if excess > 0 && files[excess - 1].0 == files[excess].0 {
            let stamp = files[excess].0;
            let first = files.partition_point(|(time, _)| *time < stamp);
            let end = files.partition_point(|(time, _)| *time <= stamp);
            files[first..end]
                .sort_by_cached_key(|(_, path)| insertion_stamp(path).unwrap_or_default());
        }
        for (_, path) in files.into_iter().take(excess) {
            fs::remove_file(path).ok()?;
        }
        Some(())
    }

    pub(crate) fn record_shell(&self, content: &str, value: &Value) -> Option<ResultRef> {
        self.record(
            content,
            MAX_SHELL_CHARS,
            &Origin::Builtin("execute_shell_command".into()),
            status(value, value["success"] == true),
        )
    }

    fn record(
        &self,
        text: &str,
        limit: usize,
        origin: &Origin,
        source: Value,
    ) -> Option<ResultRef> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = self.path_for(&id)?;
        let original_chars = text.chars().count();
        let stored_chars = original_chars.min(limit);
        let content = match text.char_indices().nth(limit) {
            Some((end, _)) => &text[..end],
            None => text,
        };
        let mut offsets: Vec<usize> = content
            .char_indices()
            .step_by(BLOCK_CHARS)
            .map(|(at, _)| at)
            .collect();
        offsets.push(content.len());
        let mut stamp = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(&self.dir).ok()?;
        self.prune()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        *stamp = stamp.saturating_add(1).max(u64::try_from(now).ok()?);
        let header = json!({"insertion":*stamp,"origin":origin,"source":source,"original_chars":original_chars,"stored_chars":stored_chars,"offsets":offsets});
        let header = header.to_string();
        if header.len() + 1 > MAX_HEADER_BYTES as usize {
            return None;
        }
        let mut file = File::create_new(&path).ok()?;
        writeln!(file, "{header}").ok()?;
        file.write_all(content.as_bytes()).ok()?;
        Some(ResultRef {
            id,
            original_chars,
            stored_chars,
        })
    }

    #[cfg(test)]
    pub(crate) fn get(&self, id: &str) -> Option<StoredToolResult> {
        self.read_blocks(id, None, |_| true)
    }

    // Grep requires the whole bounded source. Range reads jump straight to the
    // containing block, even for a short page at the end of a long shell stream.
    fn read_blocks(
        &self,
        id: &str,
        offset: Option<usize>,
        allowed: impl FnOnce(&Origin) -> bool,
    ) -> Option<StoredToolResult> {
        let path = self.path_for(id)?;
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file()
            || meta.modified().ok()?.elapsed().ok()? >= TTL
            || meta.len() > (MAX_SHELL_CHARS * 4) as u64 + MAX_HEADER_BYTES
        {
            return None;
        }
        let mut file = BufReader::new(File::open(&path).ok()?);
        let mut header = String::new();
        let header_len = file
            .by_ref()
            .take(MAX_HEADER_BYTES)
            .read_line(&mut header)
            .ok()?;
        let header: Value = serde_json::from_str(&header).ok()?;
        let origin: Origin = serde_json::from_value(header["origin"].clone()).ok()?;
        if !allowed(&origin) {
            return None;
        }
        let mut source = header["source"].clone();
        source
            .as_object_mut()?
            .insert("tool".into(), origin.id().into());
        let stored_chars = header["stored_chars"].as_u64()? as usize;
        let offsets = header["offsets"].as_array()?;
        if stored_chars > MAX_SHELL_CHARS
            || offsets.len() != stored_chars.div_ceil(BLOCK_CHARS) + 1
            || offsets.first()?.as_u64()? != 0
            || offsets.last()?.as_u64()? != meta.len().checked_sub(header_len as u64)?
        {
            return None;
        }
        let first = offset.unwrap_or(0).min(stored_chars) / BLOCK_CHARS;
        let last = if offset.is_some() {
            (first + 2).min(offsets.len() - 1)
        } else {
            offsets.len() - 1
        };
        let from = offsets[first].as_u64()?;
        let len = offsets[last].as_u64()?.checked_sub(from)?;
        let block_start = first * BLOCK_CHARS;
        let expected = stored_chars.min(last * BLOCK_CHARS) - block_start;
        if len > (expected * 4) as u64 {
            return None;
        }
        file.seek(SeekFrom::Start(from.checked_add(header_len as u64)?))
            .ok()?;
        let mut content = String::new();
        file.take(len).read_to_string(&mut content).ok()?;
        if content.chars().count() != expected {
            return None;
        }
        Some(StoredToolResult {
            block_start,
            content,
            path,
            stored_chars,
            original_chars: header["original_chars"].as_u64()? as usize,
            source,
        })
    }

    pub(crate) fn for_model(
        &self,
        origin: Origin,
        value: &Value,
        raw: &str,
        succeeded: bool,
        can_page: bool,
    ) -> String {
        let budget = model_limit(origin.id());
        let total = raw.chars().count();
        if total <= budget {
            return raw.to_owned();
        }
        let mut out = status(value, succeeded);
        let stored = can_page
            .then(|| self.record(raw, MAX_TOOL_RESULT_CHARS, &origin, out.clone()))
            .flatten();
        out["truncated"] = true.into();
        out["total_chars"] = total.into();
        let preview = bounded_text(raw, budget, budget - 1200);
        if let Some(entry) = stored {
            out["result_id"] = entry.id.into();
            out["next_offset"] = preview.chars().count().into();
            out["stored_chars"] = entry.stored_chars.into();
            out["storage_capped"] = (entry.stored_chars < total).into();
            out["paging"] = "Pass result_id as id and next_offset as offset to read_result.".into();
        } else {
            out["storage_error"] = "Paging unavailable. Request a smaller result.".into();
        }
        out["preview"] = preview.into();
        out.to_string()
    }

    pub(crate) fn read(&self, args: &Value) -> Value {
        let invalid = || json!({"success":false,"error":"Use an id, a nonnegative offset, one positive length or limit, and optional grep text."});
        let Some(id) = args["id"].as_str().and_then(Self::sanitize_id) else {
            return invalid();
        };
        if args.get("length").is_some() && args.get("limit").is_some() {
            return invalid();
        }
        let Some(offset) = args.get("offset").map_or(Some(0), Value::as_u64) else {
            return invalid();
        };
        let Some(length) = args
            .get("length")
            .or_else(|| args.get("limit"))
            .map_or(Some(DEFAULT_READ_RESULT_LENGTH as u64), Value::as_u64)
            .filter(|n| *n > 0)
        else {
            return invalid();
        };
        let grep = match args.get("grep") {
            None => None,
            Some(Value::String(s)) if (1..=200).contains(&s.trim().chars().count()) => {
                Some(s.trim())
            }
            _ => return invalid(),
        };
        let Some(stored) =
            self.read_blocks(id, grep.is_none().then_some(offset as usize), |origin| {
                READABLE_ORIGINS
                    .try_with(|allowed| allowed.contains(origin))
                    .unwrap_or(false)
            })
        else {
            return json!({"success":false,"error":"Result unavailable or expired."});
        };
        let mut out = json!({"success":true,"id":id,"source":stored.source,
            "total_chars":stored.original_chars,"stored_chars":stored.stored_chars,
            "storage_capped":stored.stored_chars < stored.original_chars});
        let text = if let Some(pattern) = grep {
            let mut lines = Self::grep_lines(&stored.content, pattern, MAX_GREP_LINES + 1);
            out["matches_capped"] = (lines.len() > MAX_GREP_LINES).into();
            lines.truncate(MAX_GREP_LINES);
            if lines.is_empty() {
                "No matching lines.".to_owned()
            } else {
                lines.join("\n")
            }
        } else {
            stored.content
        };
        let total = if grep.is_some() {
            text.chars().count()
        } else {
            stored.stored_chars
        };
        let start = (offset as usize).min(total);
        let from = text
            .char_indices()
            .nth(start - stored.block_start)
            .map_or(text.len(), |(i, _)| i);
        let budget =
            model_limit("read_result").saturating_sub(out.to_string().chars().count() + 120);
        let page = bounded_text(
            &text[from..],
            (length as usize).min(MAX_READ_RESULT_LENGTH),
            budget,
        );
        let end = start + page.chars().count();
        out["offset"] = start.into();
        out["content"] = page.into();
        out["next_offset"] = (end < total).then_some(end).into();
        out["truncated"] = (end < total).into();
        out
    }

    pub fn grep_lines(content: &str, pattern: &str, max_lines: usize) -> Vec<String> {
        let needle = pattern.to_ascii_lowercase();
        let mut hits = Vec::new();
        for (idx, line) in content.split('\n').enumerate() {
            if hits.len() >= max_lines {
                break;
            }
            if let Some(at) = line.to_ascii_lowercase().find(&needle) {
                // A single line can be a multi-megabyte JSON document. Return
                // the actual match instead of always showing the first bytes.
                let from = line[..at]
                    .char_indices()
                    .rev()
                    .nth(76)
                    .map_or(0, |(i, _)| i);
                let snippet: String = line[from..]
                    .trim_end_matches('\r')
                    .chars()
                    .take(MAX_GREP_LINE_CHARS)
                    .collect();
                hits.push(format!("{}: {snippet}", idx + 1));
            }
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_large_unicode_spill_preserves_error_and_resumes_after_reopen() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let store = ToolResultStore::new(&dir, Some("a"));
        let value = json!({"success":false, "exit_code":23, "error":"🦀".repeat(400)});
        let raw = "a📎あ".repeat(140_000);
        let preview = store.for_model(Origin::Builtin("demo".into()), &value, &raw, false, true);
        let out: Value = serde_json::from_str(&preview).unwrap();
        assert!(out["error"].as_str().unwrap().starts_with("🦀"));
        assert_eq!(out["storage_capped"], true);
        let id = out["result_id"].as_str().unwrap();
        let reopened = ToolResultStore::new(&dir, Some("a"));
        let page = READABLE_ORIGINS.sync_scope([Origin::Builtin("demo".into())].into(), || {
            reopened.read(&json!({"id":id,"offset":399_996,"length":10}))
        });
        assert_eq!(page["source"]["exit_code"], 23);
        assert_eq!(page["content"], "a📎あa");
        assert!(page["next_offset"].is_null());
        let unscoped = ToolResultStore::new(&dir, Some(" "));
        assert!(unscoped.get(id).is_none());
        assert!(
            !unscoped
                .for_model(Origin::Builtin("demo".into()), &value, &raw, false, true)
                .contains("result_id")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn agenda_results_with_equal_filesystem_timestamps_keep_insertion_order() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let store = ToolResultStore::new(&dir, Some("tie"));
        let same = std::time::SystemTime::now() - Duration::from_secs(3);
        let mut ids = vec![];
        for _ in 0..MAX_STORED_RESULTS {
            let id = store
                .record("x", 1, &Origin::Builtin("demo".into()), json!({}))
                .unwrap()
                .id;
            File::options()
                .write(true)
                .open(store.path_for(&id).unwrap())
                .unwrap()
                .set_modified(same)
                .unwrap();
            ids.push(id);
        }
        for i in 0..5 {
            store
                .record("y", 1, &Origin::Builtin("demo".into()), json!({}))
                .unwrap();
            assert!(store.get(&ids[i]).is_none());
            assert!(store.get(&ids[i + 1]).is_some());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parity_eviction_counts_only_owned_files_across_store_instances() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let store = ToolResultStore::new(&dir, Some("a"));
        let entry = store
            .record("first", 5, &Origin::Builtin("demo".into()), json!({}))
            .unwrap();
        let unrelated = store.dir.join("other.gtr");
        fs::write(&unrelated, "not a spill").unwrap();
        for _ in 0..MAX_STORED_RESULTS {
            ToolResultStore::new(&dir, Some("b"))
                .record("next", 4, &Origin::Builtin("demo".into()), json!({}))
                .unwrap();
        }
        assert!(store.get(&entry.id).is_none());
        assert!(unrelated.exists());
        assert_eq!(
            fs::read_dir(&store.dir).unwrap().count(),
            MAX_STORED_RESULTS + 1
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn spilled_desktop_ui_tree_and_window_results_preserve_control_metadata() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let store = ToolResultStore::new(&dir, Some("desktop-spill"));
        let big_controls: Vec<Value> = (0..250)
            .map(|i| json!({"name": format!("Item {i} {}", "x".repeat(60)), "role": "ListItem"}))
            .collect();
        let value = json!({
            "success": true,
            "window_id": "win_abc123",
            "snapshot_id": "snap_999",
            "window_title": "Task Manager",
            "control_count": 250,
            "frame_id": "frame_777",
            "_inline_image_path": "gestu-frame:01234567-89ab-cdef-0123-456789abcdef.jpg",
            "controls": big_controls,
        });
        let raw = value.to_string();
        assert!(raw.chars().count() > TOOL_RESULT_SPILL_THRESHOLD_CHARS);
        let spilled = store.for_model(
            Origin::Builtin("desktop_ui_tree".into()),
            &value,
            &raw,
            true,
            true,
        );
        let out: Value = serde_json::from_str(&spilled).unwrap();
        assert_eq!(out["truncated"], true);
        assert_eq!(out["window_id"], "win_abc123");
        assert_eq!(out["snapshot_id"], "snap_999");
        assert_eq!(out["window_title"], "Task Manager");
        assert_eq!(out["control_count"], 250);
        assert_eq!(out["frame_id"], "frame_777");
        assert_eq!(
            out["_inline_image_path"],
            "gestu-frame:01234567-89ab-cdef-0123-456789abcdef.jpg"
        );
        let id = out["result_id"].as_str().unwrap();
        let page = READABLE_ORIGINS.sync_scope(
            [Origin::Builtin("desktop_ui_tree".into())].into(),
            || store.read(&json!({"id": id, "offset": 0, "length": 120})),
        );
        assert_eq!(page["source"]["window_id"], "win_abc123");
        assert_eq!(page["source"]["snapshot_id"], "snap_999");
        assert_eq!(page["source"]["window_title"], "Task Manager");
        assert_eq!(page["source"]["control_count"], 250);
        assert_eq!(page["source"]["frame_id"], "frame_777");
        assert_eq!(
            page["source"]["_inline_image_path"],
            "gestu-frame:01234567-89ab-cdef-0123-456789abcdef.jpg"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
