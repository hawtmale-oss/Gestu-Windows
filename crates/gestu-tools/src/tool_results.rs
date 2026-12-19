use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Maximum characters stored per individual tool result (matches Kotlin/Bonsai 400k cap).
pub const MAX_TOOL_RESULT_CHARS: usize = 400_000;
/// Maximum stored result files kept on disk in `<data_dir>/tool_results/` (FIFO eviction).
pub const MAX_STORED_RESULTS: usize = 64;
/// Default output threshold above which `ToolRegistry` spills a tool result to `ToolResultStore`.
pub const TOOL_RESULT_SPILL_THRESHOLD_CHARS: usize = 16_000;
/// Default page size returned by `read_result`.
pub const DEFAULT_READ_RESULT_LENGTH: usize = 6_000;
pub const MIN_READ_RESULT_LENGTH: usize = 500;
pub const MAX_READ_RESULT_LENGTH: usize = 12_000;
pub const MAX_GREP_LINES: usize = 60;
pub const MAX_GREP_LINE_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredToolResult {
    pub id: String,
    pub tool_name: Option<String>,
    pub content: String,
    pub original_chars: usize,
    pub is_capped: bool,
    pub path: PathBuf,
}

/// Bounded spill-to-disk store for oversized tool outputs (`<data_dir>/tool_results/<id>.txt`).
pub struct ToolResultStore {
    dir: PathBuf,
    max_result_chars: usize,
    max_entries: usize,
    order: Mutex<VecDeque<String>>,
}

impl ToolResultStore {
    pub fn for_data_dir(data_dir: &Path) -> Self {
        Self::new(
            data_dir.join("tool_results"),
            MAX_TOOL_RESULT_CHARS,
            MAX_STORED_RESULTS,
        )
    }

    pub fn new(dir: PathBuf, max_result_chars: usize, max_entries: usize) -> Self {
        let _ = fs::create_dir_all(&dir);
        Self {
            dir,
            max_result_chars: max_result_chars.max(MIN_READ_RESULT_LENGTH),
            max_entries: max_entries.max(1),
            order: Mutex::new(VecDeque::new()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn sanitize_id(raw: &str) -> Option<String> {
        let cleaned: String = raw
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(96)
            .collect();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    }

    pub fn record(
        &self,
        result_id: &str,
        tool_name: Option<&str>,
        content: &str,
    ) -> Option<StoredToolResult> {
        self.record_bounded(result_id, tool_name, content, self.max_result_chars)
    }

    // Pipe capture has already bounded each stream. Keep it page-able without
    // running a second, much smaller cap over the middle and tail.
    pub(crate) fn record_shell(&self, content: &str) -> Option<StoredToolResult> {
        let id = format!("ps_{}", uuid::Uuid::new_v4().simple());
        self.record_bounded(
            &id,
            Some("execute_shell_command"),
            content,
            8 * 1024 * 1024 + 512,
        )
    }

    fn record_bounded(
        &self,
        result_id: &str,
        tool_name: Option<&str>,
        content: &str,
        limit: usize,
    ) -> Option<StoredToolResult> {
        let safe_id = Self::sanitize_id(result_id)?;
        let _ = fs::create_dir_all(&self.dir);

        let original_chars = content.chars().count();
        let (stored_text, is_capped) = if original_chars <= limit {
            (content.to_string(), false)
        } else {
            let prefix: String = content.chars().take(limit).collect();
            (
                format!("{prefix}\n…[cut at {} of {original_chars} chars]", limit),
                true,
            )
        };

        let path = self.dir.join(format!("{safe_id}.txt"));
        if fs::write(&path, stored_text.as_bytes()).is_err() {
            return None;
        }

        let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        order.retain(|existing| existing != &safe_id);
        order.push_back(safe_id.clone());
        while order.len() > self.max_entries {
            if let Some(evicted) = order.pop_front() {
                let _ = fs::remove_file(self.dir.join(format!("{evicted}.txt")));
            }
        }

        Some(StoredToolResult {
            id: safe_id,
            tool_name: tool_name.map(str::to_string),
            content: stored_text,
            original_chars,
            is_capped,
            path,
        })
    }

    pub fn get(&self, result_id: &str) -> Option<StoredToolResult> {
        let safe_id = Self::sanitize_id(result_id)?;
        let path = self.dir.join(format!("{safe_id}.txt"));
        let content = fs::read_to_string(&path).ok()?;
        let original_chars = content.chars().count();
        Some(StoredToolResult {
            id: safe_id,
            tool_name: None,
            content,
            original_chars,
            is_capped: false,
            path,
        })
    }

    pub fn truncation_marker(result_id: &str, shown_chars: usize, total_chars: usize) -> String {
        format!(
            "\n…[showing {shown_chars} of {total_chars} chars. read_result id=\"{result_id}\" offset={shown_chars} for more, or grep]"
        )
    }

    pub fn truncate_for_model(
        &self,
        result_id: &str,
        tool_name: Option<&str>,
        content: &str,
        cap_chars: usize,
    ) -> String {
        let total = content.chars().count();
        if total <= cap_chars {
            return content.to_string();
        }
        let Some(stored) = self.record(result_id, tool_name, content) else {
            let prefix: String = content.chars().take(cap_chars).collect();
            return prefix;
        };
        let prefix: String = content.chars().take(cap_chars).collect();
        format!(
            "{prefix}{}",
            Self::truncation_marker(&stored.id, cap_chars, total)
        )
    }

    /// Pages or greps `content`, matching Kotlin/Bonsai `ToolResultPaging.read`.
    pub fn read_page(
        content: &str,
        offset: Option<usize>,
        length: Option<usize>,
        grep: Option<&str>,
    ) -> String {
        if let Some(pattern) = grep.map(str::trim).filter(|s| !s.is_empty()) {
            let hits = Self::grep_lines(content, pattern, MAX_GREP_LINES);
            return if hits.is_empty() {
                "No matching lines.".to_string()
            } else {
                hits.join("\n")
            };
        }

        let total = content.chars().count();
        let start = offset.unwrap_or(0).min(total);
        let req_len = length.unwrap_or(0);
        let page_len = if req_len == 0 {
            DEFAULT_READ_RESULT_LENGTH
        } else {
            req_len
        }
        .clamp(MIN_READ_RESULT_LENGTH, MAX_READ_RESULT_LENGTH);

        let page: String = content.chars().skip(start).take(page_len).collect();
        let actual_end = start + page.chars().count();

        let mut out = format!("[chars {start}–{actual_end} of {total}]\n{page}");
        if start.saturating_add(page_len) < total {
            out.push_str(&format!("\n…[more: offset {}]", start + page_len));
        }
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
