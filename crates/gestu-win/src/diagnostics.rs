use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

/// Default ring-buffer capacity for live diagnostics logs.
pub const DEFAULT_MAX_DIAGNOSTICS_ENTRIES: usize = 500;
const MAX_DIAGNOSTICS_MESSAGE_CHARS: usize = 4_096;
const REDACTED_MARKER: &str = "[REDACTED]";

/// Scrubs credentials, bearer/API tokens, JWTs, and sensitive key=value fields from diagnostics
/// lines so secrets never enter the in-memory ring buffer or exported logs (matching Android
/// `ProDiagnostics` redaction posture).
pub fn scrub_diagnostics_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let rest = &input[i..];

        // 1. Authorization: Bearer <token> or standalone Bearer <token>
        if rest.len() >= 7 && rest[..7].eq_ignore_ascii_case("bearer ") {
            out.push_str(&rest[..7]);
            i += 7;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                out.push(bytes[i] as char);
                i += 1;
            }
            let tok_start = i;
            while i < bytes.len() && is_token_char(bytes[i]) {
                i += 1;
            }
            if i > tok_start {
                out.push_str(REDACTED_MARKER);
            }
            continue;
        }

        // 2. Known provider key prefixes and JWTs (`eyJ...`)
        if let Some(prefix_len) = match_secret_token_prefix(rest) {
            let mut end = i + prefix_len;
            while end < bytes.len() && is_token_char(bytes[end]) {
                end += 1;
            }
            if end - i >= 16 {
                out.push_str(REDACTED_MARKER);
                i = end;
                continue;
            }
        }

        // 3. Sensitive key=value or "key":"value" pairs
        if let Some((key_end, val_start, val_end)) = match_sensitive_kv(input, i) {
            out.push_str(&input[i..key_end]);
            out.push_str(&input[key_end..val_start]);
            out.push_str(REDACTED_MARKER);
            i = val_end;
            continue;
        }

        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=' | b'~')
}

fn match_secret_token_prefix(s: &str) -> Option<usize> {
    for prefix in [
        "sk-ant-",
        "sk-proj-",
        "sk-or-",
        "sk-",
        "gsk_",
        "xai-",
        "AIza",
        "ghp_",
        "gho_",
        "ghu_",
        "github_pat_",
        "eyJ",
    ] {
        if s.starts_with(prefix) {
            return Some(prefix.len());
        }
    }
    None
}

fn match_sensitive_kv(input: &str, start: usize) -> Option<(usize, usize, usize)> {
    const KEYS: &[&str] = &[
        "api_key",
        "apikey",
        "authorization",
        "access_token",
        "refresh_token",
        "seat_token",
        "purchase_token",
        "virtual_key",
        "client_secret",
        "password",
        "passwd",
        "cookie",
        "x-api-key",
        "secret",
    ];
    let rest = &input[start..];
    if start > 0 {
        let prev = input.as_bytes()[start - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let matched_key = KEYS
        .iter()
        .find(|k| rest.len() > k.len() && rest[..k.len()].eq_ignore_ascii_case(k))?;
    let mut pos = start + matched_key.len();
    let bytes = input.as_bytes();
    if pos < bytes.len() && bytes[pos] == b'"' {
        pos += 1;
    }
    while pos < bytes.len() && bytes[pos] == b' ' {
        pos += 1;
    }
    if pos >= bytes.len() || !matches!(bytes[pos], b'=' | b':') {
        return None;
    }
    pos += 1;
    while pos < bytes.len() && bytes[pos] == b' ' {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }
    let key_end = start + matched_key.len();
    let (val_start, val_end) = if bytes[pos] == b'"' || bytes[pos] == b'\'' {
        let quote = bytes[pos];
        let v_start = pos + 1;
        let mut v_end = v_start;
        while v_end < bytes.len() && bytes[v_end] != quote {
            v_end += 1;
        }
        (v_start, v_end)
    } else {
        let mut v_start = pos;
        if matched_key.eq_ignore_ascii_case("authorization") {
            let tail = &input[v_start..];
            for scheme in ["bearer ", "basic ", "token ", "digest "] {
                if tail.len() > scheme.len() && tail[..scheme.len()].eq_ignore_ascii_case(scheme) {
                    v_start += scheme.len();
                    while v_start < bytes.len() && bytes[v_start] == b' ' {
                        v_start += 1;
                    }
                    break;
                }
            }
        }
        let mut v_end = v_start;
        while v_end < bytes.len()
            && !bytes[v_end].is_ascii_whitespace()
            && !matches!(bytes[v_end], b',' | b';' | b')' | b'}' | b']' | b'"' | b'\'')
        {
            v_end += 1;
        }
        (v_start, v_end)
    };
    if val_end <= val_start {
        return None;
    }
    Some((key_end, val_start, val_end))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsLogEntry {
    pub timestamp_epoch_ms: i64,
    pub timestamp_iso: String,
    pub level: String,
    pub target: String,
    pub message: String,
}

/// Thread-safe bounded diagnostics log ring buffer for live app, MCP, and local-LLM logs.
#[derive(Clone)]
pub struct DiagnosticsLogBuffer {
    entries: Arc<Mutex<VecDeque<DiagnosticsLogEntry>>>,
    max_entries: usize,
}

impl Default for DiagnosticsLogBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosticsLogBuffer {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_MAX_DIAGNOSTICS_ENTRIES)
    }

    pub fn with_capacity(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            entries: Arc::new(Mutex::new(VecDeque::with_capacity(cap))),
            max_entries: cap,
        }
    }

    pub fn push(
        &self,
        level: impl Into<String>,
        target: impl Into<String>,
        message: impl Into<String>,
    ) {
        let now = Utc::now();
        let raw_msg = scrub_diagnostics_secrets(&message.into());
        let bounded_msg: String = raw_msg
            .chars()
            .take(MAX_DIAGNOSTICS_MESSAGE_CHARS)
            .collect();
        let entry = DiagnosticsLogEntry {
            timestamp_epoch_ms: now.timestamp_millis(),
            timestamp_iso: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            level: level.into(),
            target: target.into(),
            message: bounded_msg,
        };
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= self.max_entries {
            guard.pop_front();
        }
        guard.push_back(entry);
    }

    pub fn snapshot(&self) -> Vec<DiagnosticsLogEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn export_text(&self) -> String {
        let items = self.snapshot();
        let mut out = String::with_capacity(items.len() * 96);
        for item in items {
            out.push('[');
            out.push_str(&item.timestamp_iso);
            out.push_str("] [");
            out.push_str(&item.level);
            out.push_str("] ");
            out.push_str(&item.target);
            out.push_str(": ");
            out.push_str(&item.message);
            out.push('\n');
        }
        out
    }
}

/// `tracing_subscriber::Layer` capturing live tracing events into a `DiagnosticsLogBuffer`.
pub struct DiagnosticsLayer {
    buffer: DiagnosticsLogBuffer,
}

impl DiagnosticsLayer {
    pub fn new(buffer: DiagnosticsLogBuffer) -> Self {
        Self { buffer }
    }

    pub fn buffer(&self) -> DiagnosticsLogBuffer {
        self.buffer.clone()
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: Option<String>,
    fields: Vec<(String, String)>,
}

impl MessageVisitor {
    fn format_message(self) -> String {
        let mut parts = Vec::new();
        if let Some(msg) = self.message
            && !msg.is_empty()
        {
            parts.push(msg);
        }
        for (k, v) in self.fields {
            parts.push(format!("{k}={v}"));
        }
        parts.join(" ")
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let formatted = format!("{value:?}");
        if field.name() == "message" {
            self.message = Some(formatted);
        } else {
            self.fields.push((field.name().to_string(), formatted));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields
                .push((field.name().to_string(), value.to_string()));
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields
            .push((field.name().to_string(), value.to_string()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields
            .push((field.name().to_string(), value.to_string()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.fields
            .push((field.name().to_string(), value.to_string()));
    }
}

impl<S: Subscriber> Layer<S> for DiagnosticsLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let msg = visitor.format_message();
        self.buffer.push(meta.level().as_str(), meta.target(), msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_scrubber_redacts_bearer_api_keys_jwts_and_sensitive_kv() {
        let buf = DiagnosticsLogBuffer::new();
        buf.push(
            "ERROR",
            "gestu::pro",
            "failed Authorization: Bearer tok_secret_1234567890 api_key=sk-ant-1234567890abcdef1234 \"refresh_token\":\"rt_xyz987654321\" jwt=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def",
        );
        let exported = buf.export_text();
        assert!(!exported.contains("tok_secret_1234567890"), "{exported}");
        assert!(!exported.contains("sk-ant-1234567890abcdef1234"), "{exported}");
        assert!(!exported.contains("rt_xyz987654321"), "{exported}");
        assert!(!exported.contains("eyJhbGciOiJIUzI1Ni"), "{exported}");
        assert!(exported.contains("[REDACTED]"), "{exported}");
    }
}
