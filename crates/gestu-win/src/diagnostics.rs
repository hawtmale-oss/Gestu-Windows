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
        let raw_msg = message.into();
        let bounded_msg: String = raw_msg.chars().take(MAX_DIAGNOSTICS_MESSAGE_CHARS).collect();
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
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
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
        self.buffer
            .push(meta.level().as_str(), meta.target(), msg);
    }
}
