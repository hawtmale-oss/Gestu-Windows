//! Daily-rotated structured JSONL step & tool-call trace logger.
//!
//! Writes one compact JSON line per turn lifecycle step (`checkpoint_applied`, `turn_start`,
//! `compaction`, `llm_response`, `tool_start`, `tool_end`, `steering`, `turn_complete`,
//! `turn_error`) into `<logs_dir>/gestu-trace-<YYYY-MM-DD>.jsonl` whenever Live Wire Tap is
//! enabled and Total Privacy Mode is off.
//!
//! Never logs provider API keys or auth headers, serializes writes under an in-process mutex so
//! parallel tool calls and concurrent subagents never interleave partial lines, and silently
//! ignores I/O errors so tracing can never disrupt an active turn.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::Utc;
use serde_json::{Value, json};

pub const TRACE_ARGS_MAX_CHARS: usize = 4_000;
pub const TRACE_OUTPUT_MAX_CHARS: usize = 6_000;
pub const TRACE_TEXT_MAX_CHARS: usize = 2_000;
pub const TRACE_REASONING_MAX_CHARS: usize = 1_500;

static WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// Returns `<logs_dir>/gestu-trace-<YYYY-MM-DD>.jsonl` for the current UTC date.
pub fn daily_trace_path(logs_dir: &Path) -> PathBuf {
    let date = Utc::now().format("%Y-%m-%d");
    logs_dir.join(format!("gestu-trace-{date}.jsonl"))
}

/// UTF-8 char-boundary safe truncation for trace previews.
pub fn truncate_trace_str(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let kept: String = text.chars().take(max_chars).collect();
    let omitted = total.saturating_sub(max_chars);
    format!("{kept}…[+{omitted} chars]")
}

/// Appends a single JSON object line (auto-stamped with UTC `ts` if absent) to today's
/// `gestu-trace-YYYY-MM-DD.jsonl` file and flushes immediately for live tailing.
pub fn append_trace_event(logs_dir: &Path, mut payload: Value) {
    if let Value::Object(ref mut map) = payload
        && !map.contains_key("ts")
    {
        map.insert(
            "ts".to_string(),
            json!(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        );
    }
    let Ok(line) = serde_json::to_string(&payload) else {
        return;
    };

    let lock = WRITE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = match lock.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    if fs::create_dir_all(logs_dir).is_err() {
        return;
    }
    let path = daily_trace_path(logs_dir);
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let _ = writeln!(file, "{line}");
    let _ = file.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn truncate_trace_str_is_utf8_safe_with_multibyte_chars() {
        let s = "hello — 世界 🚀 end";
        let cut = truncate_trace_str(s, 8);
        assert!(cut.starts_with("hello — "));
        assert!(cut.contains("…[+"));
        assert!(std::str::from_utf8(cut.as_bytes()).is_ok());
        assert_eq!(truncate_trace_str("short", 100), "short");
    }

    #[test]
    fn append_trace_event_writes_valid_jsonl_lines() {
        let tmp = std::env::temp_dir().join(format!("gestu-trace-test-{}", Uuid::new_v4()));
        append_trace_event(
            &tmp,
            json!({
                "event": "tool_start",
                "turn_id": "abc123",
                "agent": "main",
                "name": "execute_shell_command",
                "arguments": "{\"command\":\"Get-Date\"}"
            }),
        );
        append_trace_event(
            &tmp,
            json!({
                "event": "tool_end",
                "turn_id": "abc123",
                "agent": "main",
                "name": "execute_shell_command",
                "succeeded": true,
                "duration_ms": 42
            }),
        );

        let path = daily_trace_path(&tmp);
        let raw = fs::read_to_string(&path).expect("trace file exists");
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 2);
        let v0: Value = serde_json::from_str(lines[0]).expect("valid json line 0");
        let v1: Value = serde_json::from_str(lines[1]).expect("valid json line 1");
        assert_eq!(v0["event"], "tool_start");
        assert_eq!(v0["name"], "execute_shell_command");
        assert!(v0["ts"].as_str().is_some_and(|s| s.ends_with('Z')));
        assert_eq!(v1["event"], "tool_end");
        assert_eq!(v1["duration_ms"], 42);

        let _ = fs::remove_dir_all(&tmp);
    }
}
