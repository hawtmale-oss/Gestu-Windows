//! Per-conversation turn runtime (S1b extraction from `state.rs`).
//!
//! Previously every turn fought over singleton slots on `AppController`
//! (`is_streaming`, `stream_text`/`stream_reasoning`/`stream_status`,
//! `turn_cancel_tx`, `steering_queue`, `stream_started_at`,
//! `pending_steering_count`), so two conversations could never stream
//! concurrently even though `ChatTurnEngine` itself is stateless. Each
//! conversation now owns a [`TurnRuntime`] held in a registry on the
//! controller; the four `is_streaming.swap(true)` entry guards
//! (send/edit/regenerate/retry), cancel/stop, the steering queue and the
//! TurnEvent forwarding all operate on the originating conversation's
//! runtime.
//!
//! Compatibility shims: `ui/chat.rs`, `ui/shell.rs`, `voice.rs` and
//! `model_picker.rs` read `AppController.is_streaming`,
//! `.stream_text`, `.stream_reasoning`, `.stream_status` and
//! `.pending_steering_count` as plain fields. Those fields are now the
//! `Active*` proxy types below, which delegate to the *active*
//! conversation's runtime, so those files compile and behave unchanged
//! for the single-turn UI path. The proxies are read/load-oriented
//! snapshots (see [`ActiveStringSlot::write`] for the write shim); new
//! code should use [`TurnRuntime`] directly via
//! `AppController::runtime_for` / `AppController::active_runtime`.
//!
//! Residual singleton coupling (documented, owned by S3 UI work):
//! `chat_messages` is still the single visible conversation's message
//! list — event forwarding appends to it only when the turn's
//! conversation is the active one (originating indices for DB upserts
//! are tracked per-turn regardless). Provider/service selection and
//! other `AppSettings` remain global.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

use gestu_llm::engine::SteeringQueue;
use tokio::sync::watch;

/// Poison-recovering lock helpers. Use these instead of expecting on
/// lock poisoning so a panicking holder can never wedge (or crash)
/// every later caller on the same lock: poisoning is the only failure
/// mode of `lock()`/`read()`/`write()`, and the recovered guard is the
/// same value a successful lock would return. (If the holder panicked
/// mid-mutation its data may be inconsistent either way — wedging
/// every later lock into a cascading panic is strictly worse.)
pub(crate) fn lock_recover<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn read_recover<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn write_recover<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Registry mapping conversation id -> that conversation's turn runtime.
pub type TurnRuntimeRegistry = RwLock<HashMap<String, Arc<TurnRuntime>>>;

/// Get the runtime for `conversation_id`, creating it on first use.
/// The same id always yields the same `Arc` (stable identity is what
/// lets stream callbacks capture their runtime up front).
pub fn runtime_for(registry: &TurnRuntimeRegistry, conversation_id: &str) -> Arc<TurnRuntime> {
    if let Some(existing) = read_recover(registry).get(conversation_id) {
        return Arc::clone(existing);
    }
    let mut map = write_recover(registry);
    Arc::clone(
        map.entry(conversation_id.to_owned())
            .or_insert_with(|| Arc::new(TurnRuntime::new(conversation_id))),
    )
}

/// Live metadata for an in-flight tool call (including exact shell commands, file paths,
/// URLs, search queries, and elapsed execution time) shown in Chat while executing.
#[derive(Debug, Clone)]
pub struct LiveToolCall {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub subtitle: Option<String>,
    pub is_shell: bool,
    pub started_at: Instant,
}

impl LiveToolCall {
    /// Only aggregate counts reach the desktop. The command may contain secrets.
    pub fn progress(&self, now: Instant) -> Option<String> {
        let secs = now.saturating_duration_since(self.started_at).as_secs();
        if secs < 2 {
            return None;
        }
        let amount = gestu_tools::progress::amount(&self.id).unwrap_or(0);
        let time = format!("{}:{:02}", secs / 60, secs % 60);
        let label = match self.name.as_str() {
            "fs_search" if amount > 0 => format!("Scanning files · {amount} checked"),
            "fs_search" | "fs_list" => "Scanning files".into(),
            "fs_read" => "Reading a file".into(),
            "execute_shell_command" => {
                let cmd = self.detail.to_ascii_lowercase();
                let action = if [
                    "get-childitem",
                    "select-string",
                    "-recurse",
                    "rg ",
                    "dir /s",
                    "enumeratefiles",
                ]
                .iter()
                .any(|p| cmd.contains(p))
                {
                    "Scanning files"
                } else if cmd.contains("get-content") || cmd.contains("readalltext") {
                    "Reading files"
                } else {
                    "PowerShell"
                };
                if amount == 0 {
                    format!("{action} · waiting for output")
                } else if amount >= 1048576 {
                    format!("{action} · {:.1} MB received", amount as f64 / 1048576.)
                } else if amount >= 1024 {
                    format!("{action} · {} KB received", amount / 1024)
                } else {
                    format!("{action} · {amount} B received")
                }
            }
            _ => return None,
        };
        Some(format!("{time} · {label}"))
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Extracts a clean, human-readable preview (`(detail, subtitle, is_shell)`) from a tool name
/// and its raw JSON arguments so users can see the exact shell command or target while it runs.
pub fn summarize_live_tool_call(name: &str, arguments: &str) -> (String, Option<String>, bool) {
    let lower = name.trim().to_ascii_lowercase();
    let parsed = serde_json::from_str::<serde_json::Value>(arguments).ok();
    let str_field = |key: &str| -> Option<String> {
        parsed
            .as_ref()
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    if matches!(lower.as_str(), "execute_shell_command" | "bg_start") {
        let cmd = str_field("command")
            .or_else(|| str_field("cmd"))
            .or_else(|| str_field("script"))
            .unwrap_or_else(|| arguments.trim().to_string());
        let cwd = str_field("cwd")
            .or_else(|| str_field("working_directory"))
            .map(|c| format!("cwd: {}", truncate_chars(&c, 90)));
        return (truncate_chars(&cmd, 420), cwd, true);
    }

    if lower.starts_with("fs_") || lower == "apply_patch" || lower == "open_file" {
        let target = str_field("path")
            .or_else(|| str_field("file_path"))
            .or_else(|| str_field("target"))
            .or_else(|| str_field("pattern"));
        let extra = str_field("query")
            .or_else(|| str_field("pattern"))
            .filter(|q| target.as_deref() != Some(q.as_str()))
            .map(|q| format!("pattern: {}", truncate_chars(&q, 90)));
        if let Some(t) = target {
            return (truncate_chars(&t, 220), extra, false);
        }
    }

    if matches!(
        lower.as_str(),
        "browser_navigate" | "web_fetch" | "open_url"
    ) && let Some(url) = str_field("url")
    {
        return (truncate_chars(&url, 220), None, false);
    }

    if lower == "web_search"
        && let Some(q) = str_field("query")
    {
        return (truncate_chars(&q, 200), None, false);
    }

    if lower == "browser_eval"
        && let Some(expr) = str_field("expression").or_else(|| str_field("script"))
    {
        return (truncate_chars(&expr, 260), None, true);
    }

    if lower == "browser_click" {
        if let Some(sel) = str_field("selector").or_else(|| str_field("text")) {
            return (truncate_chars(&sel, 160), None, false);
        }
        if let (Some(x), Some(y)) = (
            parsed
                .as_ref()
                .and_then(|v| v.get("x"))
                .and_then(|v| v.as_f64()),
            parsed
                .as_ref()
                .and_then(|v| v.get("y"))
                .and_then(|v| v.as_f64()),
        ) {
            let cs = str_field("coord_space").unwrap_or_else(|| "screenshot".into());
            return (format!("click ({x:.0}, {y:.0}) [{cs}]"), None, false);
        }
        if let Some(idx) = parsed
            .as_ref()
            .and_then(|v| v.get("index"))
            .and_then(|v| v.as_u64())
        {
            return (format!("click element [{idx}]"), None, false);
        }
    }

    if lower == "browser_tabs" {
        let act = str_field("action").unwrap_or_else(|| "list".into());
        let target = str_field("profile")
            .or_else(|| str_field("url"))
            .or_else(|| str_field("tab_id"))
            .map(|t| truncate_chars(&t, 120));
        return (
            match target {
                Some(t) => format!("{act}: {t}"),
                None => act,
            },
            None,
            false,
        );
    }

    if lower == "browser_screenshot" {
        if let (Some(x), Some(y)) = (
            parsed
                .as_ref()
                .and_then(|v| v.get("x"))
                .and_then(|v| v.as_f64()),
            parsed
                .as_ref()
                .and_then(|v| v.get("y"))
                .and_then(|v| v.as_f64()),
        ) {
            return (format!("region crop at ({x:.0}, {y:.0})"), None, false);
        }
        if let Some(wait) = parsed
            .as_ref()
            .and_then(|v| v.get("wait_ms"))
            .and_then(|v| v.as_u64())
            && wait > 0
        {
            return (format!("viewport capture (wait {wait}ms)"), None, false);
        }
        return ("viewport capture".to_string(), None, false);
    }

    if lower.starts_with("subagent") {
        let role = str_field("role").or_else(|| str_field("agent_id"));
        let prompt = str_field("prompt")
            .or_else(|| str_field("message"))
            .map(|p| truncate_chars(&p, 160));
        if let Some(r) = role {
            return (r, prompt, false);
        }
    }

    if let Some(obj) = parsed.as_ref().and_then(|v| v.as_object()) {
        let parts: Vec<String> = obj
            .iter()
            .take(4)
            .map(|(k, v)| {
                let val = match v {
                    serde_json::Value::String(s) => truncate_chars(s, 90),
                    other => truncate_chars(&other.to_string(), 70),
                };
                format!("{k}={val}")
            })
            .collect();
        if !parts.is_empty() {
            return (truncate_chars(&parts.join(" · "), 240), None, false);
        }
    }

    let raw = arguments.trim();
    if raw.is_empty() || raw == "{}" {
        (String::new(), None, false)
    } else {
        (truncate_chars(raw, 220), None, false)
    }
}

/// All mutable state belonging to one conversation's in-flight turn.
/// Field types/semantics mirror the former `AppController` singletons
/// exactly (`AtomicBool` guard, `RwLock<String>` stream buffers,
/// `watch::Sender<bool>` cancel slot, engine `SteeringQueue`).
pub struct TurnRuntime {
    pub coordinate_agents: AtomicBool,
    pub is_streaming: AtomicBool,
    pub stream_text: RwLock<String>,
    pub stream_reasoning: RwLock<String>,
    pub stream_status: RwLock<String>,
    // Holds the last public assistant excerpt across the gap between text
    // deltas and tool execution. Scoped to the originating chat and turn.
    pub latest_public: RwLock<Option<PublicExcerpt>>,
    pub active_tools: RwLock<Vec<LiveToolCall>>,
    pub stream_started_at: Mutex<Option<Instant>>,
    pub stream_first_token_at: Mutex<Option<Instant>>,
    pub stream_emitted_chars: AtomicUsize,
    pub pending_steering_count: AtomicUsize,
    pub steering_queue: Arc<SteeringQueue>,
    cancel_tx: Mutex<Option<watch::Sender<bool>>>,
}

#[derive(Clone)]
pub struct PublicExcerpt {
    pub text: String,
    pub at: Instant,
    pub final_reply: bool,
}

impl TurnRuntime {
    pub fn new(_conversation_id: &str) -> Self {
        Self {
            coordinate_agents: AtomicBool::new(false),
            is_streaming: AtomicBool::new(false),
            stream_text: RwLock::new(String::new()),
            stream_reasoning: RwLock::new(String::new()),
            stream_status: RwLock::new(String::new()),
            latest_public: RwLock::new(None),
            active_tools: RwLock::new(Vec::new()),
            stream_started_at: Mutex::new(None),
            stream_first_token_at: Mutex::new(None),
            stream_emitted_chars: AtomicUsize::new(0),
            pending_steering_count: AtomicUsize::new(0),
            steering_queue: Arc::new(SteeringQueue::new()),
            cancel_tx: Mutex::new(None),
        }
    }

    /// Claim the streaming slot. Returns `true` if a turn was already
    /// streaming on THIS runtime (the former `swap(true)` guard).
    pub fn begin(&self) -> bool {
        self.is_streaming.swap(true, Ordering::SeqCst)
    }

    /// Release the streaming slot (counts as the former
    /// `is_streaming.store(false, ..)` on early-exit paths).
    pub fn end(&self) {
        self.is_streaming.store(false, Ordering::SeqCst);
    }

    pub fn is_active(&self) -> bool {
        self.is_streaming.load(Ordering::SeqCst)
    }

    /// S9b: queued steering messages, oldest first (composer chips).
    pub fn queued_steering(&self) -> Vec<String> {
        self.steering_queue.snapshot()
    }

    /// S9b: remove one queued steering message; keeps the legacy
    /// pending counter in step best-effort (engine drain is truth).
    pub fn remove_queued_steering(&self, index: usize) -> Option<String> {
        let removed = self.steering_queue.remove_at(index)?;
        self.pending_steering_count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                Some(n.saturating_sub(1))
            })
            .ok();
        Some(removed)
    }

    /// Install this turn's cancel sender, replacing any stale one
    /// (mirrors `*turn_cancel_tx.lock() = Some(cancel_tx)`).
    pub fn set_cancel(&self, tx: watch::Sender<bool>) {
        *lock_recover(&self.cancel_tx) = Some(tx);
    }

    /// Fire this runtime's cancel signal only. Returns `true` if a
    /// sender was present. Mirrors `stop_streaming`'s take+send.
    pub fn cancel(&self) -> bool {
        match lock_recover(&self.cancel_tx).take() {
            Some(tx) => {
                let _ = tx.send(true);
                true
            }
            None => false,
        }
    }

    /// Pre-turn reset formerly inlined in `spawn_turn_from_history`:
    /// clear stream buffers, mark `Thinking...`, stamp start time,
    /// drop queued steering and reset its counter.
    pub fn reset_for_turn(&self) {
        *write_recover(&self.latest_public) = None;
        *write_recover(&self.stream_text) = String::new();
        *write_recover(&self.stream_reasoning) = String::new();
        *write_recover(&self.stream_status) = "Thinking...".into();
        write_recover(&self.active_tools).clear();
        *lock_recover(&self.stream_started_at) = Some(Instant::now());
        *lock_recover(&self.stream_first_token_at) = None;
        self.stream_emitted_chars.store(0, Ordering::Relaxed);
        self.steering_queue.clear();
        self.pending_steering_count.store(0, Ordering::SeqCst);
    }

    /// Post-turn teardown formerly inlined at the end of
    /// `spawn_turn_from_history`.
    pub fn finish_turn(&self) {
        self.is_streaming.store(false, Ordering::SeqCst);
        write_recover(&self.active_tools).clear();
        *lock_recover(&self.stream_started_at) = None;
        *lock_recover(&self.stream_first_token_at) = None;
        self.stream_emitted_chars.store(0, Ordering::Relaxed);
        self.steering_queue.clear();
        self.pending_steering_count.store(0, Ordering::SeqCst);
        *write_recover(&self.stream_status) = String::new();
    }

    pub fn start_tool(&self, id: String, name: String, arguments: &str) {
        let (detail, subtitle, is_shell) = summarize_live_tool_call(&name, arguments);
        let mut guard = write_recover(&self.active_tools);
        if let Some(existing) = guard.iter_mut().find(|t| !id.is_empty() && t.id == id) {
            existing.detail = detail;
            existing.subtitle = subtitle;
            existing.is_shell = is_shell;
            return;
        }
        guard.push(LiveToolCall {
            id,
            name,
            detail,
            subtitle,
            is_shell,
            started_at: Instant::now(),
        });
    }

    pub fn finish_tool(&self, id: &str, name: &str) {
        let mut guard = write_recover(&self.active_tools);
        if !id.is_empty()
            && let Some(pos) = guard.iter().position(|t| t.id == id)
        {
            guard.remove(pos);
            return;
        }
        if let Some(pos) = guard.iter().position(|t| t.name == name) {
            guard.remove(pos);
        }
    }

    pub fn active_tools_snapshot(&self) -> Vec<LiveToolCall> {
        read_recover(&self.active_tools).clone()
    }

    pub fn has_active_tools(&self) -> bool {
        !read_recover(&self.active_tools).is_empty()
    }

    fn note_stream_chars(&self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        {
            let mut first = lock_recover(&self.stream_first_token_at);
            if first.is_none() {
                *first = Some(Instant::now());
            }
        }
        self.stream_emitted_chars
            .fetch_add(delta.chars().count(), Ordering::Relaxed);
    }

    pub fn append_text(&self, delta: &str) {
        self.note_stream_chars(delta);
        write_recover(&self.stream_text).push_str(delta);
    }

    pub fn note_public_message(&self, msg: &gestu_storage::models::ChatMessage) {
        if msg.role != gestu_storage::models::ChatRole::Assistant || msg.status_note {
            return;
        }
        let text = msg.text();
        if text.trim().is_empty() {
            return;
        }
        let final_reply = msg.tool_calls().is_empty();
        let excerpt = if final_reply {
            text.chars().take(650).collect()
        } else {
            Self::public_tail(&text).to_owned()
        };
        *write_recover(&self.latest_public) = Some(PublicExcerpt {
            text: excerpt,
            at: Instant::now(),
            final_reply,
        });
    }

    pub fn public_tail(text: &str) -> &str {
        let start = text.char_indices().rev().nth(649).map_or(0, |(i, _)| i);
        &text[start..]
    }

    pub fn append_reasoning(&self, delta: &str) {
        self.note_stream_chars(delta);
        write_recover(&self.stream_reasoning).push_str(delta);
    }

    /// Returns `(live_estimated_tok_per_sec, ttft_secs)` for the active stream.
    pub fn live_stream_metrics(&self) -> (Option<f64>, Option<f32>) {
        let started = *lock_recover(&self.stream_started_at);
        let first = *lock_recover(&self.stream_first_token_at);
        let ttft = match (started, first) {
            (Some(s), Some(f)) => Some(f.saturating_duration_since(s).as_secs_f32()),
            _ => None,
        };
        let chars = self.stream_emitted_chars.load(Ordering::Relaxed);
        let live_tps = first.and_then(|f| {
            let decode_secs = f.elapsed().as_secs_f64();
            if decode_secs >= 0.15 && chars >= 8 {
                Some((chars as f64 / 3.8) / decode_secs)
            } else {
                None
            }
        });
        (live_tps, ttft)
    }

    pub fn set_status(&self, status: impl Into<String>) {
        *write_recover(&self.stream_status) = status.into();
    }

    /// `TurnEvent::MessageAppended` clears whatever streamed text /
    /// reasoning preceded the persisted message.
    pub fn clear_stream_deltas(&self) {
        *write_recover(&self.stream_text) = String::new();
        *write_recover(&self.stream_reasoning) = String::new();
    }

    /// Combined buffered length, for the forwarder's adaptive refresh
    /// cadence.
    pub fn stream_deltas_len(&self) -> usize {
        read_recover(&self.stream_text).len() + read_recover(&self.stream_reasoning).len()
    }

    pub fn stream_elapsed_secs(&self) -> Option<f32> {
        lock_recover(&self.stream_started_at).map(|started| started.elapsed().as_secs_f32())
    }
}

/// Shared handle resolving "the active conversation's runtime" from a
/// registry plus the controller's current-conversation-id cell. Every
/// legacy-field proxy holds one clone of this.
#[derive(Clone)]
pub struct ActiveRuntimeRef {
    registry: Arc<TurnRuntimeRegistry>,
    current_conversation_id: Arc<RwLock<String>>,
}

impl ActiveRuntimeRef {
    pub fn new(
        registry: Arc<TurnRuntimeRegistry>,
        current_conversation_id: Arc<RwLock<String>>,
    ) -> Self {
        Self {
            registry,
            current_conversation_id,
        }
    }

    pub fn active_conversation_id(&self) -> String {
        read_recover(&self.current_conversation_id).clone()
    }

    pub fn resolve(&self) -> Arc<TurnRuntime> {
        let id = self.active_conversation_id();
        runtime_for(&self.registry, &id)
    }
}

/// Shim for the former `pub is_streaming: AtomicBool` field. Supports
/// the `load`/`store`/`swap` surface existing callers use, delegated
/// to the active conversation's runtime.
#[derive(Clone)]
pub struct ActiveStreamingFlag {
    active: ActiveRuntimeRef,
}

impl ActiveStreamingFlag {
    pub fn new(active: ActiveRuntimeRef) -> Self {
        Self { active }
    }

    pub fn load(&self, ordering: Ordering) -> bool {
        self.active.resolve().is_streaming.load(ordering)
    }

    pub fn store(&self, value: bool, ordering: Ordering) {
        self.active.resolve().is_streaming.store(value, ordering);
    }

    pub fn swap(&self, value: bool, ordering: Ordering) -> bool {
        self.active.resolve().is_streaming.swap(value, ordering)
    }
}

/// Shim for the former `pub pending_steering_count: AtomicUsize` field
/// (UI reads `load` only; full atomic surface provided anyway).
#[derive(Clone)]
pub struct ActiveAtomicUsize {
    active: ActiveRuntimeRef,
}

impl ActiveAtomicUsize {
    pub fn new(active: ActiveRuntimeRef) -> Self {
        Self { active }
    }

    pub fn load(&self, ordering: Ordering) -> usize {
        self.active.resolve().pending_steering_count.load(ordering)
    }

    pub fn store(&self, value: usize, ordering: Ordering) {
        self.active
            .resolve()
            .pending_steering_count
            .store(value, ordering);
    }

    pub fn fetch_add(&self, value: usize, ordering: Ordering) -> usize {
        self.active
            .resolve()
            .pending_steering_count
            .fetch_add(value, ordering)
    }

    pub fn fetch_sub(&self, value: usize, ordering: Ordering) -> usize {
        self.active
            .resolve()
            .pending_steering_count
            .fetch_sub(value, ordering)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamSlot {
    Text,
    Reasoning,
    Status,
}

impl StreamSlot {
    fn lock<'a>(&self, runtime: &'a TurnRuntime) -> &'a RwLock<String> {
        match self {
            Self::Text => &runtime.stream_text,
            Self::Reasoning => &runtime.stream_reasoning,
            Self::Status => &runtime.stream_status,
        }
    }
}

/// Owned snapshot returned by [`ActiveStringSlot::read`]. Derefs to
/// `String` (so `.len()`, `.is_empty()`, string formatting all work)
/// and is deliberately NOT `Clone`: existing callers clone the
/// snapshot, which must resolve through the deref to `String::clone`
/// and yield a `String`, not a snapshot copy.
pub struct ActiveStringSnapshot(String);

impl Deref for ActiveStringSnapshot {
    type Target = String;

    fn deref(&self) -> &String {
        &self.0
    }
}

impl DerefMut for ActiveStringSnapshot {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.0
    }
}

/// Write-back guard returned by [`ActiveStringSlot::write`]. Holds a
/// snapshot taken at `write()` time and writes it back to the active
/// runtime's slot on drop, so assignment through the guard and
/// `push_str` on it keep working. This is a
/// compatibility shim only — two live write guards do not see each
/// other's edits; new code writes the `TurnRuntime` fields directly.
pub struct ActiveStringWriteGuard {
    runtime: Arc<TurnRuntime>,
    slot: StreamSlot,
    buffer: String,
}

impl Deref for ActiveStringWriteGuard {
    type Target = String;

    fn deref(&self) -> &String {
        &self.buffer
    }
}

impl DerefMut for ActiveStringWriteGuard {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.buffer
    }
}

impl Drop for ActiveStringWriteGuard {
    fn drop(&mut self) {
        let mut guard = write_recover(self.slot.lock(&self.runtime));
        *guard = std::mem::take(&mut self.buffer);
    }
}

/// Shim for the former `pub stream_text/stream_reasoning/stream_status:
/// RwLock<String>` fields (UI and debug endpoints read them). `read()`
/// and `write()` return snapshot `Result`s (always `Ok` — poison is
/// recovered internally instead of surfaced); prefer the inherent
/// `read_recover()` below for reads, which hands back the snapshot
/// directly and can never panic.
#[derive(Clone)]
pub struct ActiveStringSlot {
    active: ActiveRuntimeRef,
    slot: StreamSlot,
}

impl ActiveStringSlot {
    pub fn new(active: ActiveRuntimeRef, slot: StreamSlot) -> Self {
        Self { active, slot }
    }

    pub fn text(active: ActiveRuntimeRef) -> Self {
        Self::new(active, StreamSlot::Text)
    }

    pub fn reasoning(active: ActiveRuntimeRef) -> Self {
        Self::new(active, StreamSlot::Reasoning)
    }

    pub fn status(active: ActiveRuntimeRef) -> Self {
        Self::new(active, StreamSlot::Status)
    }

    pub fn read(&self) -> Result<ActiveStringSnapshot, String> {
        let runtime = self.active.resolve();
        Ok(ActiveStringSnapshot(
            read_recover(self.slot.lock(&runtime)).clone(),
        ))
    }

    pub fn write(&self) -> Result<ActiveStringWriteGuard, String> {
        let runtime = self.active.resolve();
        let buffer = read_recover(self.slot.lock(&runtime)).clone();
        Ok(ActiveStringWriteGuard {
            runtime,
            slot: self.slot,
            buffer,
        })
    }

    /// Panic-free snapshot: `read()` is always `Ok` (poison is
    /// recovered internally), so the `Err` fallback is unreachable in
    /// practice and yields an empty snapshot rather than panicking.
    pub fn read_recover(&self) -> ActiveStringSnapshot {
        self.read()
            .unwrap_or_else(|_| ActiveStringSnapshot(String::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry_with_ab() -> (Arc<TurnRuntimeRegistry>, Arc<TurnRuntime>, Arc<TurnRuntime>) {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));
        let a = runtime_for(&registry, "conv-a");
        let b = runtime_for(&registry, "conv-b");
        (registry, a, b)
    }

    #[test]
    fn f2a_two_runtimes_are_fully_independent() {
        let (_registry, a, b) = registry_with_ab();

        // Streaming claim is per-runtime.
        assert!(!a.begin(), "first begin on A claims the slot");
        assert!(a.begin(), "second begin on A sees A already streaming");
        assert!(!b.is_active(), "B must be unaffected by A's guard");
        assert!(!b.begin(), "B can claim its own slot while A streams");

        // Stream buffers, status, started-at are per-runtime.
        a.append_text("hello ");
        a.append_text("from A");
        a.append_reasoning("thinking A");
        a.set_status("Running tool...");
        *lock_recover(&a.stream_started_at) = Some(Instant::now());
        assert_eq!(*read_recover(&a.stream_text), "hello from A");
        assert_eq!(*read_recover(&a.stream_reasoning), "thinking A");
        assert_eq!(*read_recover(&b.stream_text), "");
        assert_eq!(*read_recover(&b.stream_reasoning), "");
        assert_eq!(*read_recover(&b.stream_status), "");
        assert!(b.stream_elapsed_secs().is_none());

        // Steering queue + counter are per-runtime.
        a.steering_queue.enqueue("steer A only");
        let count_a = a.pending_steering_count.fetch_add(1, Ordering::SeqCst) + 1;
        assert_eq!(count_a, 1);
        assert!(a.steering_queue.has_pending());
        assert!(!b.steering_queue.has_pending(), "B queue must stay empty");
        assert_eq!(b.pending_steering_count.load(Ordering::SeqCst), 0);
        assert_eq!(a.steering_queue.drain(), vec!["steer A only".to_string()]);
        assert!(!a.steering_queue.has_pending());

        // Cancel is per-runtime: firing A must not cancel B.
        let (tx_a, rx_a) = watch::channel(false);
        let (tx_b, rx_b) = watch::channel(false);
        a.set_cancel(tx_a);
        b.set_cancel(tx_b);
        assert!(a.cancel());
        assert!(*rx_a.borrow(), "A's receiver must observe cancel");
        assert!(!*rx_b.borrow(), "B must NOT observe A's cancel");
        assert!(b.is_active(), "B still streaming after A cancelled");
        assert!(!a.cancel(), "A's sender was consumed by the first cancel");

        // Ending A does not end B; reset/finish are scoped too.
        a.end();
        assert!(!a.is_active());
        assert!(b.is_active());
        b.reset_for_turn();
        assert_eq!(*read_recover(&b.stream_status), "Thinking...");
        assert_eq!(
            *read_recover(&a.stream_status),
            "Running tool...",
            "B's reset must not touch A's slots"
        );
        b.finish_turn();
        assert!(!b.is_active());
        assert!(b.stream_elapsed_secs().is_none());
    }

    #[test]
    fn f2b_runtime_for_same_id_same_arc_different_ids_differ() {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));

        let a1 = runtime_for(&registry, "conv-a");
        a1.append_text("persisted across lookups");
        let a2 = runtime_for(&registry, "conv-a");
        assert!(Arc::ptr_eq(&a1, &a2), "same id must return the same Arc");
        assert_eq!(
            *read_recover(&a2.stream_text),
            "persisted across lookups",
            "re-lookup must not reset runtime state"
        );

        let b = runtime_for(&registry, "conv-b");
        assert!(!Arc::ptr_eq(&a1, &b), "different ids must differ");
        assert_eq!(read_recover(&registry).len(), 2);

        // Empty id is just another key (e.g. legacy/global chat).
        let anon = runtime_for(&registry, "");
        assert!(!Arc::ptr_eq(&anon, &a1));
        assert!(Arc::ptr_eq(&anon, &runtime_for(&registry, "")));
    }

    /// F2c stand-in at runtime-isolation level: two concurrent "turn"
    /// tasks claiming their own runtimes, appending deltas and
    /// honouring only their own cancel. A true controller-level test
    /// would need a constructible `AppController` + mock engine;
    /// `AppController::initialize` performs single-instance/DPAPI/DB/
    /// tray setup against the real data dir and `ChatTurnEngine` is a
    /// concrete HTTP client (its loopback mock server in gestu-llm
    /// tests drives the engine alone), so no such seam exists here.
    #[test]
    fn f2c_concurrent_turn_tasks_isolate_streams_and_cancel() {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        runtime.block_on(async {
            let a = runtime_for(&registry, "conv-a");
            let b = runtime_for(&registry, "conv-b");

            let (cancel_tx_a, mut cancel_rx_a) = watch::channel(false);
            let (cancel_tx_b, cancel_rx_b) = watch::channel(false);
            a.set_cancel(cancel_tx_a);
            b.set_cancel(cancel_tx_b);

            let task_a = {
                let a = Arc::clone(&a);
                tokio::spawn(async move {
                    assert!(!a.begin());
                    a.append_text("a1");
                    // Park until cancelled, then stop appending.
                    let _ = cancel_rx_a.changed().await;
                    a.append_text("a-after-cancel");
                    a.end();
                })
            };
            let task_b = {
                let b = Arc::clone(&b);
                let cancel_rx_b = cancel_rx_b.clone();
                tokio::spawn(async move {
                    assert!(!b.begin(), "B claims its slot while A streams");
                    b.append_text("b1");
                    // Yield so A's cancel lands while B is mid-turn.
                    tokio::task::yield_now().await;
                    assert!(!*cancel_rx_b.borrow(), "B must not observe A's cancel");
                    b.append_text("b2");
                    b.end();
                })
            };

            // Give both tasks a chance to claim + append before cancelling A.
            tokio::task::yield_now().await;
            assert!(a.cancel(), "cancelling A only");
            task_a.await.expect("task A");
            task_b.await.expect("task B");

            assert_eq!(*read_recover(&a.stream_text), "a1a-after-cancel");
            assert_eq!(
                *read_recover(&b.stream_text),
                "b1b2",
                "B's stream continued past A's cancel, unaffected"
            );
            assert!(!*cancel_rx_b.borrow());
            assert!(!a.is_active() && !b.is_active());
        });
    }

    #[test]
    fn active_proxies_delegate_to_active_runtime_and_follow_switch() {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));
        let current = Arc::new(RwLock::new("conv-a".to_string()));
        let active = ActiveRuntimeRef::new(Arc::clone(&registry), Arc::clone(&current));

        let streaming = ActiveStreamingFlag::new(active.clone());
        let text = ActiveStringSlot::text(active.clone());
        let status = ActiveStringSlot::status(active.clone());
        let pending = ActiveAtomicUsize::new(active);

        // Initially A: empty slots, not streaming.
        assert!(!streaming.load(Ordering::SeqCst));
        let snapshot_text: String = text.read().expect("st").clone();
        assert_eq!(snapshot_text, "");
        assert_eq!(text.read().expect("st").len(), 0);

        // Write-back shim: assignment through the write guard lands in A.
        *text.write().expect("st") = "hello A".into();
        *status.write().expect("ss") = "Thinking...".into();
        let a = runtime_for(&registry, "conv-a");
        assert!(!a.begin());
        let count = pending.fetch_add(1, Ordering::SeqCst) + 1;
        assert_eq!(count, 1);
        assert_eq!(a.pending_steering_count.load(Ordering::SeqCst), 1);

        assert!(streaming.load(Ordering::SeqCst));
        let snapshot_text: String = text.read().expect("st").clone();
        assert_eq!(snapshot_text, "hello A");
        assert_eq!(status.read().expect("ss").clone(), "Thinking...");

        // Switch active conversation to B: proxies now resolve to B.
        *write_recover(&current) = "conv-b".into();
        assert!(!streaming.load(Ordering::SeqCst), "B is not streaming");
        let b_text: String = text.read().expect("st").clone();
        assert_eq!(b_text, "", "B's text slot starts empty");
        assert_eq!(pending.load(Ordering::SeqCst), 0);

        // Writes while B is active land in B only.
        text.write().expect("st").push_str("hello B");
        let b = runtime_for(&registry, "conv-b");
        assert_eq!(*read_recover(&b.stream_text), "hello B");
        assert_eq!(*read_recover(&a.stream_text), "hello A");

        // Switching back restores A's view (its turn may still be live).
        *write_recover(&current) = "conv-a".into();
        assert!(streaming.load(Ordering::SeqCst));
        let back_text: String = text.read().expect("st").clone();
        assert_eq!(back_text, "hello A");
    }

    #[test]
    fn live_tool_tracking_extracts_shell_commands_and_clears_on_finish() {
        let rt = TurnRuntime::new("conv-live-tools");
        rt.start_tool(
            "call-1".into(),
            "execute_shell_command".into(),
            r#"{"command":"cargo test -p gestu-app","cwd":"C:\\repo"}"#,
        );
        rt.start_tool(
            "call-2".into(),
            "browser_navigate".into(),
            r#"{"url":"https://example.com/dashboard"}"#,
        );
        assert!(rt.has_active_tools());
        let snap = rt.active_tools_snapshot();
        assert_eq!(snap.len(), 2);
        assert!(snap[0].is_shell);
        assert_eq!(snap[0].detail, "cargo test -p gestu-app");
        assert_eq!(snap[0].subtitle.as_deref(), Some("cwd: C:\\repo"));
        assert!(!snap[1].is_shell);
        assert_eq!(snap[1].detail, "https://example.com/dashboard");

        rt.finish_tool("call-1", "execute_shell_command");
        assert_eq!(rt.active_tools_snapshot().len(), 1);
        rt.finish_turn();
        assert!(!rt.has_active_tools());
    }
}
