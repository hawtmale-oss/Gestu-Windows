use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::future::join_all;
use gestu_storage::models::{ChatMessage, ChatRole, MessagePart, ResponseStat, ToolCallRecord};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use url::{Host, Url};
use uuid::Uuid;

use crate::adapters::{StreamRequest, stream_chat_with_local_llama};
use crate::catalog::ServiceDef;
use crate::compaction::{PromptBudgetArbitrator, ToolResultPruner};
use crate::local_llama::LocalLlamaEngine;
use crate::lock_recover;
use crate::pricing::estimate_cost_usd;
use crate::pro::{FreeManagedCloudManager, ProManager};
use crate::stream::{LlmError, ServiceCredentials, StreamEvent, StreamingChatResponse, ToolSchema};

pub const MAX_TOOL_ITERATIONS: usize = 60;
pub const FULL_ACCESS_MAX_TOOL_ITERATIONS: usize = 150;

pub fn max_tool_iterations_for(full_access_enabled: bool) -> usize {
    if full_access_enabled {
        FULL_ACCESS_MAX_TOOL_ITERATIONS
    } else {
        MAX_TOOL_ITERATIONS
    }
}
pub const MAX_API_RETRIES: usize = 2;
pub const MAX_OVERFLOW_RECOVERY_RETRIES: usize = 2;
pub const MAX_REPEATED_TOOL_BATCHES: usize = 3;
pub const MAX_REPEATED_INTERACTIVE_BATCHES: usize = 12;

/// Cache-aware batch window for inline `browser_screenshot` / `desktop_screenshot` frames inside
/// a multi-step agent loop. Instead of evicting an image on every single step (which mutates the
/// prompt prefix and busts DeepSeek / OpenAI / Anthropic / local KV caching every call), we let
/// up to `TRIGGER` frames accumulate at 100% prefix-cache hit rate, then prune all older frames
/// down to `KEEP` in a single batch.
pub const INLINE_SCREENSHOT_BATCH_TRIGGER_REMOTE: usize = 4;
pub const INLINE_SCREENSHOT_KEEP_REMOTE: usize = 2;
pub const INLINE_SCREENSHOT_BATCH_TRIGGER_LARGE_CTX: usize = 14;
pub const INLINE_SCREENSHOT_KEEP_LARGE_CTX: usize = 6;
pub const INLINE_SCREENSHOT_LARGE_CTX_MIN_TOKENS: usize = 500_000;
pub const INLINE_SCREENSHOT_BATCH_TRIGGER_LOCAL: usize = 3;
pub const INLINE_SCREENSHOT_KEEP_LOCAL: usize = 1;

/// Selects `(trigger, keep_recent)` for batch inline screenshot pruning based on whether
/// the target is local and its resolved context window. Models with `>= 500_000` context
/// (DeepSeek-V4, Meta Muse 1M, Gemini 1M, Grok 500K–2M) defer batch pruning to 14 frames
/// (keeping 6 recent) so mid-turn pruning does not bust 14K–28K cached prefix tokens.
pub fn inline_screenshot_window_for(is_local: bool, ctx_window: usize) -> (usize, usize) {
    if is_local {
        (
            INLINE_SCREENSHOT_BATCH_TRIGGER_LOCAL,
            INLINE_SCREENSHOT_KEEP_LOCAL,
        )
    } else if ctx_window >= INLINE_SCREENSHOT_LARGE_CTX_MIN_TOKENS {
        (
            INLINE_SCREENSHOT_BATCH_TRIGGER_LARGE_CTX,
            INLINE_SCREENSHOT_KEEP_LARGE_CTX,
        )
    } else {
        (
            INLINE_SCREENSHOT_BATCH_TRIGGER_REMOTE,
            INLINE_SCREENSHOT_KEEP_REMOTE,
        )
    }
}

/// Returns `true` when a `desktop_*` tool result completed cleanly without an error,
/// UIPI elevation block, `no_change`/`no_visible_change` dead-click, or `_harness_hint`
/// loop-breaker recovery signal.
pub fn tool_output_is_clean_desktop_progress(
    tool_name: &str,
    succeeded: bool,
    content: &str,
) -> bool {
    if !succeeded || !tool_name.starts_with("desktop_") {
        return false;
    }
    if let Ok(val) = serde_json::from_str::<Value>(content.trim()) {
        if val.get("success") == Some(&Value::Bool(false))
            || val.get("ok") == Some(&Value::Bool(false))
            || val.get("no_change") == Some(&Value::Bool(true))
            || val.get("no_visible_change") == Some(&Value::Bool(true))
            || val.get("changed") == Some(&Value::Bool(false))
            || val.get("uipi_blocked") == Some(&Value::Bool(true))
            || val.get("_harness_hint").is_some()
        {
            return false;
        }
        if val
            .get("error")
            .is_some_and(|e| !e.is_null() && e.as_str() != Some(""))
        {
            return false;
        }
        if val
            .get("status")
            .and_then(|s| s.as_str())
            .is_some_and(|s| {
                let low = s.to_ascii_lowercase();
                low == "no_change"
                    || low == "error"
                    || low == "failed"
                    || low == "blocked"
                    || low == "elevated_blocked"
            })
        {
            return false;
        }
    }
    true
}

/// Computes an optional single-iteration `thinking_effort` step-down for fast routine GUI
/// continuations: when `iteration > 0`, the prior iteration executed a clean `desktop_*` step
/// (no errors, no `no_change` recovery), and configured thinking is `Default` or `Medium`,
/// steps down to `"minimal"` for Meta Muse (`muse-ember*`/`muse-spark*`/`muse-wonder*`) and
/// `"low"` for DeepSeek (`deepseek-*`), preserving full effort on `iteration == 0` planning
/// and whenever an error or recovery occurs.
pub fn dynamic_gui_continuation_effort(
    iteration: usize,
    prev_iter_clean_desktop_step: bool,
    service_id: &str,
    model_id: &str,
    configured_thinking_effort: &str,
) -> Option<&'static str> {
    if iteration == 0 || !prev_iter_clean_desktop_step {
        return None;
    }
    let depth = crate::stream::ThinkingDepth::from_wire(configured_thinking_effort);
    if !matches!(
        depth,
        crate::stream::ThinkingDepth::Default | crate::stream::ThinkingDepth::Medium
    ) {
        return None;
    }
    let key = model_id
        .rsplit('/')
        .next()
        .unwrap_or(model_id)
        .trim()
        .to_ascii_lowercase();
    if key.starts_with("muse-ember")
        || key.starts_with("muse-spark")
        || key.starts_with("muse-wonder")
    {
        return Some("minimal");
    }
    if service_id == "deepseek" || key.starts_with("deepseek-") {
        return Some("low");
    }
    None
}

/// Maps a control/screenshot tool name to its visual surface (`"desktop"` vs `"browser"`)
/// so pixel-identical frames emitted by different tools on the same surface (e.g.
/// `desktop_screenshot` followed by `desktop_click(observe=true)`) deduplicate properly.
pub fn screenshot_surface_key(tool_name: &str) -> &'static str {
    if tool_name.starts_with("browser_") {
        "browser"
    } else if tool_name.starts_with("desktop_") {
        "desktop"
    } else {
        "other"
    }
}

fn attached_screenshot_surface(msg: &ChatMessage) -> Option<&'static str> {
    if msg.role != ChatRole::User || !msg.status_note || msg.attachments.is_empty() {
        return None;
    }
    let mut surface = None;
    for a in &msg.attachments {
        let s = match a.file_name.as_deref() {
            Some("browser_screenshot.jpg") => "browser",
            Some("desktop_screenshot.jpg") => "desktop",
            _ => return None,
        };
        surface = Some(s);
    }
    surface
}

fn is_inline_tool_screenshot_msg(msg: &ChatMessage) -> bool {
    attached_screenshot_surface(msg).is_some()
}

/// Strips older inline tool screenshot attachments in a single cache-friendly batch once the
/// count reaches `trigger`, retaining the newest `keep_recent` screenshots and never touching
/// user-uploaded images or `fs_read` files.
pub fn prune_inline_screenshots_batch(
    request_history: &mut [ChatMessage],
    trigger: usize,
    keep_recent: usize,
) -> usize {
    let shot_indices: Vec<usize> = request_history
        .iter()
        .enumerate()
        .filter_map(|(idx, m)| is_inline_tool_screenshot_msg(m).then_some(idx))
        .collect();
    if shot_indices.len() < trigger || shot_indices.len() <= keep_recent {
        return 0;
    }
    let prune_count = shot_indices.len() - keep_recent;
    let first_pruned = shot_indices[0];
    for &idx in &shot_indices[..prune_count] {
        let msg = &mut request_history[idx];
        let kind = msg
            .attachments
            .first()
            .and_then(|a| a.file_name.as_deref())
            .unwrap_or("screenshot.jpg")
            .to_string();
        msg.attachments.clear();
        msg.parts = vec![MessagePart::Text(format!(
            "[Earlier {kind} image pruned in batch to save vision tokens — only the newest screenshots remain attached.]"
        ))];
    }
    // Clear any Responses API chain IDs from the first mutated position onward so follow-up calls
    // replay the freshly pruned history cleanly.
    for msg in &mut request_history[first_pruned..] {
        msg.responses_id = None;
    }
    prune_count
}
pub const MAX_SAME_TOOL_STREAK: usize = 8;
pub const MAX_EMPTY_SEARCH_STREAK: usize = 4;
pub const MAX_LOCAL_RESEARCH_BATCHES: usize = 6;
pub const MAX_REMOTE_RESEARCH_BATCHES: usize = 10;
pub const RESEARCH_GRACE_BATCHES_AFTER_NUDGE: usize = 2;

/// Returns `true` when `err` indicates the local or remote provider rejected the request
/// because the prompt exceeded the model's context window (`exceed_context_size_error`,
/// `context_length_exceeded`, `maximum context length`, `prompt is too long`, etc.).
pub fn is_context_overflow_error(err: &LlmError) -> bool {
    let msg = match err {
        LlmError::BadRequest { message, .. } => message.as_str(),
        LlmError::Generic(message) => message.as_str(),
        _ => return false,
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("exceed_context_size_error")
        || lower.contains("exceeds the available context size")
        || lower.contains("exceeds context")
        || lower.contains("context_length_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("maximum number of tokens")
        || lower.contains("prompt is too long")
        || lower.contains("input is too long")
        || lower.contains("too many tokens")
        || (lower.contains("context window")
            && (lower.contains("exceed")
                || lower.contains("overflow")
                || lower.contains("too long")
                || lower.contains("limit")))
        || (lower.contains("token limit")
            && (lower.contains("exceed") || lower.contains("reached")))
        || (lower.contains("n_ctx") && (lower.contains("exceed") || lower.contains("overflow")))
}

/// Extracts an explicit context window limit reported in a provider's 400 overflow error body
/// (e.g., `"n_ctx":8192`, `available context size (8192 tokens)`, `maximum context length is 16384`).
pub fn parse_context_limit_from_error(err: &LlmError) -> Option<usize> {
    let msg = match err {
        LlmError::BadRequest { message, .. } => message.as_str(),
        LlmError::Generic(message) => message.as_str(),
        _ => return None,
    };
    if let Ok(val) = serde_json::from_str::<Value>(msg.trim()) {
        let json_ctx = val
            .get("error")
            .and_then(|e| e.get("n_ctx"))
            .or_else(|| val.get("n_ctx"))
            .and_then(|v| v.as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| (512..=4_000_000).contains(&n));
        if json_ctx.is_some() {
            return json_ctx;
        }
    }
    let lower = msg.to_ascii_lowercase();
    for marker in [
        "\"n_ctx\":",
        "available context size (",
        "maximum context length is ",
        "maximum context length: ",
        "context length of ",
        "context window of ",
        "context window is ",
        "context size (",
    ] {
        if let Some(pos) = lower.find(marker) {
            let tail = lower[pos + marker.len()..].trim_start();
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<usize>()
                && (512..=4_000_000).contains(&n)
            {
                return Some(n);
            }
        }
    }
    None
}

/// Returns `true` when `tool_name` is a search, discovery, or directory/list lookup tool whose
/// empty or repeated results should be treated as non-progressing by the loop guard.
pub fn is_search_or_list_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("search")
        || lower.contains("find")
        || lower.contains("list")
        || lower.contains("grep")
        || lower.contains("glob")
        || lower.contains("lookup")
        || lower.contains("query")
        || lower.ends_with("_ls")
        || lower == "ls"
}

/// Returns `true` when a search/list tool output carries zero matches (`"count":0`, `"matches":[]`,
/// `"results":[]`, `"entries":[]`, `"items":[]`, `"files":[]`, `"tools":[]`, or empty payload).
pub fn is_empty_search_result(tool_name: &str, content: &str) -> bool {
    if !is_search_or_list_tool(tool_name) {
        return false;
    }
    let trimmed = content.trim();
    if trimmed.is_empty() || trimmed == "[]" || trimmed == "{}" {
        return true;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        match val {
            Value::Array(arr) => return arr.is_empty(),
            Value::Object(map) => {
                if let Some(count) = map
                    .get("count")
                    .or_else(|| map.get("total"))
                    .and_then(|v| v.as_u64())
                    && count == 0
                {
                    return true;
                }
                let list_keys = [
                    "matches", "results", "entries", "items", "files", "tools", "emails",
                    "memories",
                ];
                let mut saw_list_key = false;
                let mut any_non_empty = false;
                for key in list_keys {
                    if let Some(Value::Array(arr)) = map.get(key) {
                        saw_list_key = true;
                        if !arr.is_empty() {
                            any_non_empty = true;
                        }
                    }
                }
                if saw_list_key && !any_non_empty {
                    return true;
                }
            }
            _ => {}
        }
    }
    // Fast substring fallback for non-standard or truncated JSON payloads.
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("\"count\":0")
        || compact.contains("\"matches\":[]")
        || compact.contains("\"results\":[]")
        || compact.contains("\"entries\":[]")
}

/// Returns `true` for web-research / external-lookup tools whose runaway loops should be nudged
/// to synthesize an answer. Local codebase exploration (`fs_list`, `fs_search`, `fs_read`,
/// `git_*`, `todo_write`, `find_tools`, `load_tools`, `skill_*`, `bg_*`) is deliberately excluded
/// so multi-step software engineering tasks can explore a repository freely before editing.
pub fn is_research_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if matches!(
        lower.as_str(),
        "fs_list"
            | "fs_search"
            | "fs_read"
            | "find_tools"
            | "load_tools"
            | "skill_list"
            | "skill_load"
            | "todo_write"
            | "bg_list"
            | "bg_output"
            | "team_inbox"
            | "team_task_list"
            | "mcp_list_resources"
            | "mcp_list_prompts"
            | "list_tasks"
            | "list_commitments"
            | "list_email_accounts"
            | "list_email_folders"
            | "list_emails"
            | "search_emails"
            | "memory_search"
            | "memory_recall"
    ) || lower.starts_with("git_")
        || lower.starts_with("doc_")
        || lower.starts_with("lsp_")
        || lower.starts_with("subagent")
        || lower.starts_with("browser_")
        || lower.starts_with("desktop_")
    {
        return false;
    }
    if is_search_or_list_tool(&lower) {
        return true;
    }
    lower == "web_fetch"
        || lower == "read_result"
        || lower.contains("fetch")
        || lower.contains("scrape")
        || lower.contains("http_get")
}

/// Returns `true` for stateful interactive / observation tools (`browser_*`, `desktop_*`,
/// background process/subagent polling, shell/git checks) where calling with identical arguments
/// (e.g. repeated `browser_screenshot({})` or `browser_scroll({"direction":"down"})`) legitimately
/// observes changing state over time and deserves output-change tracking plus a higher unchanged
/// repeat ceiling.
pub fn is_stateful_interactive_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    lower.starts_with("browser_")
        || lower.starts_with("desktop_")
        || matches!(
            lower.as_str(),
            "bg_output"
                | "bg_list"
                | "subagent_status"
                | "subagent_list"
                | "team_inbox"
                | "team_task_list"
                | "execute_shell_command"
                | "git_status"
                | "git_diff"
        )
}

/// Returns `true` when a successful write tool call should be deduplicated against identical
/// back-to-back repeats within the same turn (preventing accidental duplicate emails,
/// notifications, or identical file rewrites).
///
/// Crucially, `execute_shell_command`, `bg_*`, `git_*`, `browser_*`, `desktop_*`, `fs_edit`,
/// `apply_patch`, and `subagent` are NEVER deduplicated across iterations so coding verification
/// loops (`cargo test` → edit → `cargo test`) and interactive browser/UI steps always execute
/// fresh.
pub fn should_dedupe_write_across_turn(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if lower == "execute_shell_command"
        || lower == "fs_edit"
        || lower == "apply_patch"
        || lower == "subagent"
        || lower.starts_with("subagent_")
        || lower.starts_with("team_")
        || lower == "send_message"
        || lower.starts_with("bg_")
        || lower.starts_with("git_")
        || lower.starts_with("browser_")
        || lower.starts_with("desktop_")
        || lower.starts_with("skill_")
    {
        return false;
    }
    true
}

/// Returns `true` when an identical duplicate tool call inside the SAME planned batch should
/// reuse the first call's result instead of executing twice.
///
/// Stateful interactive/control tools (`desktop_*`, `browser_*`, etc.) are NEVER deduplicated
/// intra-batch so intentional repeated `desktop_scroll`, `desktop_press_keys`, or `desktop_click`
/// calls in one planned batch all execute.
pub fn should_dedupe_within_batch(tool_name: &str, ordered: bool, is_write_tool: bool) -> bool {
    if crate::control::is_control(tool_name) || is_stateful_interactive_tool(tool_name) {
        return false;
    }
    !ordered || is_write_tool
}

fn strip_volatile_search_fields(val: &mut Value) {
    match val {
        Value::Object(map) => {
            map.retain(|k, _| {
                !matches!(
                    k.as_str(),
                    "search_id"
                        | "request_id"
                        | "trace_id"
                        | "query_id"
                        | "timestamp"
                        | "duration_ms"
                        | "elapsed_ms"
                )
            });
            for (k, v) in map.iter_mut() {
                if k == "content"
                    && let Value::String(inner_str) = v
                    && let Ok(mut parsed) = serde_json::from_str::<Value>(inner_str.trim())
                {
                    strip_volatile_search_fields(&mut parsed);
                    *inner_str = parsed.to_string();
                } else {
                    strip_volatile_search_fields(v);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                strip_volatile_search_fields(item);
            }
        }
        _ => {}
    }
}

fn search_output_hash(tool_name: &str, content: &str) -> u64 {
    let mut h = DefaultHasher::new();
    tool_name.to_ascii_lowercase().hash(&mut h);
    let trimmed = content.trim();
    if let Ok(mut parsed) = serde_json::from_str::<Value>(trimmed) {
        strip_volatile_search_fields(&mut parsed);
        parsed.to_string().hash(&mut h);
    } else {
        trimmed.hash(&mut h);
    }
    h.finish()
}

/// Computes weighted decode-only tokens/sec across all iterations of a turn:
/// 1. When local/timings reports `(predicted_tokens, predicted_ms)`, uses weighted sum `sum(n) / sum(ms)`.
/// 2. Otherwise falls back to any reported `tok/s`, or decode-only `output_tokens / decode_secs`
///    (excluding TTFT/prefill, retries, and tool execution time).
pub fn compute_weighted_tok_per_sec(
    timings_predicted_tokens: f64,
    timings_predicted_ms: f64,
    fallback_reported_tok_per_sec: Option<f64>,
    total_output_tokens: i64,
    total_decode_ms: f64,
) -> f64 {
    if timings_predicted_tokens > 0.0 && timings_predicted_ms > 0.0 {
        return timings_predicted_tokens / (timings_predicted_ms / 1000.0);
    }
    if let Some(tps) = fallback_reported_tok_per_sec
        && tps > 0.0
    {
        return tps;
    }
    if total_output_tokens > 0 && total_decode_ms > 0.0 {
        return (total_output_tokens as f64) / (total_decode_ms / 1000.0);
    }
    0.0
}

/// Aggregated per-turn telemetry surfaced on [`TurnEvent::Completed`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnStats {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_hit_tokens: i64,
    pub cache_miss_tokens: i64,
    /// Single-request context window occupancy (`input + output`) of the final LLM iteration.
    pub context_tokens_used: i64,
    pub tok_per_sec: f64,
    pub decode_elapsed_ms: i64,
    pub total_elapsed_ms: i64,
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ToolExecutionOutput {
    pub tool_call_id: String,
    pub tool_name: String,
    pub content: String,
    pub succeeded: bool,
    pub duration_ms: i64,
}

tokio::task_local! {
    /// Per-batch model route and iteration, including parallel and ordered calls.
    pub static TOOL_REQUEST: (bool, usize);
}

pub trait ToolExecutor: Send + Sync {
    fn tool_schemas(&self) -> Vec<ToolSchema>;

    /// Returns tool schemas tailored to the target runtime. On-device local models receive a
    /// compact core set plus `find_tools`/`load_tools` so prompt overhead stays low while every
    /// specialized tool remains reachable on demand.
    fn tool_schemas_for(&self, is_local: bool) -> Vec<ToolSchema> {
        let _ = is_local;
        self.tool_schemas()
    }

    fn is_write_tool(&self, name: &str) -> bool;

    fn execute_tool<'a>(
        &'a self,
        call: &'a ToolCallRecord,
    ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>>;
}

#[derive(Debug, Clone)]
pub struct ProviderCandidate {
    pub instance_id: String,
    pub service: ServiceDef,
    pub credentials: ServiceCredentials,
    pub fallback_display_name: Option<String>,
}

mod steering;
pub use steering::SteeringQueue;

/// How a mid-turn user steering correction should be delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerDelivery {
    InterruptStream,
    WaitForBoundary,
}

pub fn steer_delivery_for(tool_executing: bool) -> SteerDelivery {
    if tool_executing {
        SteerDelivery::WaitForBoundary
    } else {
        SteerDelivery::InterruptStream
    }
}

/// Returns `true` iff `raw` is a valid HTTP/HTTPS URL targeting a local loopback host
/// (`localhost`, `127.0.0.1`, or `[::1]`).
pub fn is_loopback_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Returns `true` when `candidate` may be called while Total Privacy Mode is active:
/// on-device inference (unless pointed at a non-loopback URL) or an explicitly loopback
/// OpenAI-compatible/local endpoint (never managed cloud).
pub fn is_candidate_allowed_in_total_privacy(candidate: &ProviderCandidate) -> bool {
    is_candidate_allowed_in_total_privacy_with_local_llama(candidate, None)
}

/// Like [`is_candidate_allowed_in_total_privacy`], also verifying that any configured
/// `LocalLlamaEngine::config().external_server_url` is loopback when `service.is_on_device`.
pub fn is_candidate_allowed_in_total_privacy_with_local_llama(
    candidate: &ProviderCandidate,
    local_llama: Option<&LocalLlamaEngine>,
) -> bool {
    if candidate.credentials.is_managed_route || candidate.credentials.is_free_managed_route {
        return false;
    }
    let base = candidate.credentials.base_url.trim();
    if candidate.service.is_on_device {
        if !base.is_empty() && !is_loopback_url(base) {
            return false;
        }
        if let Some(local) = local_llama {
            let ext = local.config().external_server_url;
            if !ext.is_empty() && !is_loopback_url(&ext) {
                return false;
            }
        }
        return true;
    }
    if !base.is_empty() {
        return is_loopback_url(base);
    }
    if candidate.service.id == "openai-compatible" {
        return is_loopback_url(crate::catalog::DEFAULT_OPENAI_COMPATIBLE_BASE_URL);
    }
    false
}

#[derive(Debug, Clone)]
pub enum TurnEvent {
    Status(String),
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallStarted {
        id: String,
        name: String,
        arguments: String,
    },
    ToolCallFinished {
        id: String,
        name: String,
        content: String,
        duration_ms: i64,
        succeeded: bool,
    },
    MessageAppended(Box<ChatMessage>),
    /// Emitted when context budgeting or overflow recovery compacts history so callers can
    /// persist the non-destructive boundary across subsequent turns without mutating scrollback.
    Compacted(Box<crate::compaction::CompactionCheckpoint>),
    Telemetry {
        input_tokens: i64,
        output_tokens: i64,
        cache_hit_tokens: i64,
        tok_per_sec: f64,
        elapsed_ms: i64,
        estimated_cost_usd: Option<f64>,
    },
    Completed {
        final_messages: Vec<ChatMessage>,
        used_service_id: String,
        used_model_id: String,
        fallback_service_name: Option<String>,
        stats: TurnStats,
    },
    Failed(String),
}

pub struct TurnParams {
    pub candidates: Vec<ProviderCandidate>,
    pub history: Vec<ChatMessage>,
    pub system_prompt: Option<String>,
    pub request_timeout: Option<Duration>,
    pub allow_tools: bool,
}

/// Optional per-turn execution controls (keeps `TurnParams` struct literals backwards-compatible).
#[derive(Default)]
pub struct TurnOptions<'a> {
    pub direct: Option<crate::direct::DirectTurn>,
    pub total_privacy: Option<bool>,
    pub dry_run: Option<bool>,
    pub steering_rx: Option<&'a mut mpsc::UnboundedReceiver<String>>,
    pub steering_queue: Option<&'a SteeringQueue>,
    pub context_window_override: Option<usize>,
    /// Optional agent tag forwarded to Context Mind's `/tap/ingest` (`x-context-mind-agent`),
    /// e.g. `"main"` or `"main/<subagent-role>"`.
    pub wire_tap_agent: Option<String>,
    /// Optional workspace/user lifecycle hooks (`SessionStart`, `UserPromptSubmit`, `PreCompact`, `Stop`).
    pub hooks: Option<&'a dyn TurnLifecycleHooks>,
    /// User compaction aggressiveness preset (`Auto`, `CacheFirst`, `Balanced`, `Aggressive`).
    pub compaction_mode: gestu_storage::settings::CompactionMode,
    /// When true, applies the bounded 20-msg / 32K-char heartbeat chat window and skips auto-compaction.
    pub is_heartbeat_chat: bool,
    /// Optional formatted `## Story so far` block injected ephemerally on the last user message.
    pub story_context: Option<String>,
}

/// Decision returned by a [`TurnLifecycleHooks`] callback.
#[derive(Debug, Clone, Default)]
pub struct TurnHookDecision {
    pub allow: bool,
    pub block_reason: Option<String>,
    pub additional_context: Option<String>,
}

impl TurnHookDecision {
    pub fn allow() -> Self {
        Self {
            allow: true,
            block_reason: None,
            additional_context: None,
        }
    }
}

/// Optional async lifecycle hooks fired by [`ChatTurnEngine`] without coupling `gestu-llm` to
/// `gestu-tools::hooks`.
pub trait TurnLifecycleHooks: Send + Sync {
    fn on_session_start<'a>(
        &'a self,
        conversation_id: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        let _ = conversation_id;
        Box::pin(async { TurnHookDecision::allow() })
    }
    fn on_user_prompt_submit<'a>(
        &'a self,
        prompt: &'a str,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        let _ = prompt;
        Box::pin(async { TurnHookDecision::allow() })
    }
    fn on_pre_compact<'a>(
        &'a self,
        kind: &'a str,
        estimated_tokens: usize,
        context_window: usize,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        let _ = (kind, estimated_tokens, context_window);
        Box::pin(async { TurnHookDecision::allow() })
    }
    fn on_stop<'a>(
        &'a self,
        final_text: &'a str,
        tool_calls_made: usize,
    ) -> Pin<Box<dyn Future<Output = TurnHookDecision> + Send + 'a>> {
        let _ = (final_text, tool_calls_made);
        Box::pin(async { TurnHookDecision::allow() })
    }
}

const MAX_STOP_HOOK_CONTINUATIONS: usize = 2;

#[derive(Clone)]
pub struct ChatTurnEngine {
    client: Client,
    pro: Option<Arc<ProManager>>,
    free_cloud: Option<Arc<FreeManagedCloudManager>>,
    local_llama: Option<Arc<LocalLlamaEngine>>,
    settings: Option<gestu_storage::settings::AppSettings>,
    trace_dir: Option<std::path::PathBuf>,
    total_privacy: bool,
    dry_run: bool,
}

impl ChatTurnEngine {
    pub fn new(client: Client, pro: Option<Arc<ProManager>>) -> Self {
        Self {
            client,
            pro,
            free_cloud: None,
            local_llama: None,
            settings: None,
            trace_dir: None,
            total_privacy: false,
            dry_run: false,
        }
    }

    pub fn with_settings(mut self, settings: gestu_storage::settings::AppSettings) -> Self {
        self.settings = Some(settings);
        self
    }

    pub fn with_trace_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.trace_dir = Some(dir.into());
        self
    }

    pub fn http_client(&self) -> &Client {
        &self.client
    }

    pub fn with_local_llama(mut self, local_llama: Arc<LocalLlamaEngine>) -> Self {
        self.local_llama = Some(local_llama);
        self
    }

    pub fn with_free_cloud(mut self, free_cloud: Arc<FreeManagedCloudManager>) -> Self {
        self.free_cloud = Some(free_cloud);
        self
    }

    pub fn with_total_privacy(mut self, enabled: bool) -> Self {
        self.total_privacy = enabled;
        self
    }

    pub fn with_dry_run(mut self, enabled: bool) -> Self {
        self.dry_run = enabled;
        self
    }

    pub fn local_llama(&self) -> Option<&Arc<LocalLlamaEngine>> {
        self.local_llama.as_ref()
    }

    pub async fn run_turn(
        &self,
        params: TurnParams,
        executor: Option<&dyn ToolExecutor>,
        events_tx: Option<&mpsc::UnboundedSender<TurnEvent>>,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<Vec<ChatMessage>, LlmError> {
        self.run_turn_with_options(
            params,
            executor,
            events_tx,
            cancel_rx,
            TurnOptions::default(),
        )
        .await
    }

    pub async fn run_turn_with_options(
        &self,
        params: TurnParams,
        executor: Option<&dyn ToolExecutor>,
        events_tx: Option<&mpsc::UnboundedSender<TurnEvent>>,
        cancel_rx: Option<&watch::Receiver<bool>>,
        mut options: TurnOptions<'_>,
    ) -> Result<Vec<ChatMessage>, LlmError> {
        let turn_start = Instant::now();
        let mut working_history = params.history;
        let heartbeat_floor_id = if options.is_heartbeat_chat {
            crate::compaction::heartbeat_chat_window_floor_id(&working_history)
        } else {
            None
        };
        let mut request_history = if options.is_heartbeat_chat {
            crate::compaction::apply_heartbeat_chat_window(
                &working_history,
                heartbeat_floor_id.as_deref(),
            )
        } else {
            working_history.clone()
        };

        let effective_total_privacy = options.total_privacy.unwrap_or(self.total_privacy);
        let effective_dry_run = options.dry_run.unwrap_or(self.dry_run);
        let turn_id: String = Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(12)
            .collect();
        let trace_agent = options
            .wire_tap_agent
            .as_deref()
            .unwrap_or("main")
            .to_string();
        let active_trace_dir = self.trace_dir.as_deref().filter(|_| {
            !effective_total_privacy
                && self
                    .settings
                    .as_ref()
                    .is_none_or(|s| s.live_wire_tap_enabled())
        });

        // Never auto-fallback into local/on-device inference.
        let mut remote_candidates: Vec<ProviderCandidate> = if params.candidates.len() > 1 {
            let primary = &params.candidates[0];
            let mut filtered = vec![primary.clone()];
            for c in params.candidates.iter().skip(1) {
                // Local requests stay on the PC. Free managed cloud is never an automatic
                // fallback, and a failed Free cloud request must not charge a personal key.
                if !primary.service.is_on_device
                    && !primary.credentials.is_free_managed_route
                    && !c.service.is_on_device
                    && !c.credentials.is_free_managed_route
                {
                    filtered.push(c.clone());
                }
            }
            filtered
        } else {
            params.candidates
        };

        if effective_total_privacy {
            let original_len = remote_candidates.len();
            let local_ref = self.local_llama.as_deref();
            remote_candidates
                .retain(|c| is_candidate_allowed_in_total_privacy_with_local_llama(c, local_ref));
            if remote_candidates.is_empty() && original_len > 0 {
                let err = LlmError::TotalPrivacyBlocked(
                    "All configured providers are remote cloud endpoints; select a local GGUF or loopback server while Total Privacy Mode is active."
                        .to_string(),
                );
                emit(events_tx, TurnEvent::Failed(err.to_string()));
                return Err(err);
            }
        }

        if remote_candidates.is_empty() {
            let err = LlmError::Generic("No model service configured".to_string());
            emit(events_tx, TurnEvent::Failed(err.to_string()));
            return Err(err);
        }

        // All entry points (including voice and cached credentials) share this privacy/opt-in gate.
        let first = &mut remote_candidates[0];
        if first.credentials.is_free_managed_route {
            let manager = self
                .free_cloud
                .as_ref()
                .ok_or_else(|| LlmError::Generic("Gestu Cloud is unavailable.".into()))?;
            if let Err(message) = manager.check_access() {
                emit(events_tx, TurnEvent::Failed(message.clone()));
                return Err(LlmError::Generic(message));
            }
            if first.credentials.api_key.is_empty() {
                let key = match manager
                    .ensure_free_token(false, Utc::now().timestamp_millis())
                    .await
                {
                    Ok(key) => key,
                    Err(message) => {
                        let err =
                            LlmError::Generic(format!("Gestu Cloud could not connect. {message}"));
                        emit(events_tx, TurnEvent::Failed(err.to_string()));
                        return Err(err);
                    }
                };
                if !is_loopback_url(&first.credentials.base_url) {
                    first.credentials.base_url = manager.base_url();
                }
                first.credentials.api_key = key;
            }
            if manager.is_total_privacy() {
                let err = LlmError::TotalPrivacyBlocked("Choose a local model to continue.".into());
                emit(events_tx, TurnEvent::Failed(err.to_string()));
                return Err(err);
            }
            if manager
                .state()
                .quota
                .quota_mode
                .eq_ignore_ascii_case("thinking_off")
            {
                first.credentials.thinking_effort = "off".into();
            }
        }

        let mut executed_write_ledger: HashMap<String, String> = HashMap::new();
        let mut last_batch_sig = String::new();
        let mut last_batch_output_hash: Option<u64> = None;
        let mut repeated_batch_count = 0usize;
        let mut last_single_tool: Option<String> = None;
        let mut same_tool_streak = 0usize;
        let mut last_batch_progressed = true;
        let mut empty_search_streak = 0usize;
        let mut search_stop_injected = false;
        let mut seen_search_output_hashes: HashSet<u64> = HashSet::new();
        let mut consecutive_research_batches = 0usize;
        let mut research_nudge_injected = false;
        let mut force_final_answer = false;
        let mut prev_iter_clean_desktop_step = false;
        let mut last_attached_screenshot_sig: HashMap<&'static str, u64> = HashMap::new();

        let mut active_candidate_idx = 0usize;

        let mut total_input_tokens = 0i64;
        let mut total_output_tokens = 0i64;
        let mut total_cache_hit_tokens = 0i64;
        let mut total_cache_miss_tokens = 0i64;
        let mut last_context_tokens_used = 0i64;
        let mut total_decode_ms = 0.0f64;
        let mut timings_predicted_tokens = 0.0f64;
        let mut timings_predicted_ms = 0.0f64;
        let mut last_reported_tok_per_sec: Option<f64> = None;

        let mut overflow_recovery_attempts = 0usize;

        if let Some(dir) = active_trace_dir {
            let primary = &remote_candidates[0];
            let last_user_preview = working_history
                .iter()
                .rev()
                .find(|m| m.role == ChatRole::User && !m.status_note)
                .map(|m| crate::trace_log::truncate_trace_str(&m.text(), 400))
                .unwrap_or_default();
            crate::trace_log::append_trace_event(
                dir,
                json!({
                    "event": "turn_start",
                    "turn_id": turn_id,
                    "agent": trace_agent,
                    "service": primary.service.id,
                    "model": primary.credentials.model_id,
                    "is_local": crate::catalog::is_local_endpoint(&primary.service, &primary.credentials),
                    "allow_tools": params.allow_tools,
                    "dry_run": effective_dry_run,
                    "history_msgs": working_history.len(),
                    "system_prompt_chars": params.system_prompt.as_deref().map(|s| s.chars().count()).unwrap_or(0),
                    "last_user_preview": last_user_preview,
                }),
            );
        }

        let effective_full_access = self.settings.as_ref().is_some_and(|s| {
            s.is_full_access_mode()
                && !crate::pro::is_feature_locked_now(crate::pro::ProFeature::FullAccessMode, s)
        });
        let max_tool_iterations = max_tool_iterations_for(effective_full_access);
        let mut control_session =
            crate::control::Session::new(cancel_rx.cloned(), options.steering_queue.cloned());
        let mut control_loop_tracker = crate::control::ControlLoopTracker::new();
        if let Some(user) = working_history
            .iter()
            .rev()
            .find(|m| m.role == ChatRole::User && !m.status_note)
        {
            control_session.user_instruction(&user.text());
        }

        // KV-cache-safe turn-boundary prune: run ONCE before iteration 0 so Turn 2+ starts lean
        // without mutating earlier messages on subsequent iterations of this turn.
        let boundary_prune = crate::compaction::prune_stale_desktop_history(
            &mut request_history,
            crate::compaction::TURN_BOUNDARY_DESKTOP_KEEP_IMAGES,
            crate::compaction::TURN_BOUNDARY_DESKTOP_KEEP_PAYLOADS,
        );
        if boundary_prune.pruned_images > 0 || boundary_prune.pruned_tool_payloads > 0 {
            debug!(
                pruned_images = boundary_prune.pruned_images,
                pruned_tool_payloads = boundary_prune.pruned_tool_payloads,
                saved_chars = boundary_prune.saved_chars,
                "pruned stale desktop history at turn boundary"
            );
        }

        let mut next_iteration = 0;
        let mut stop_hook_continuations = 0usize;
        let mut total_turn_tool_calls = 0usize;

        if let Some(hooks) = options.hooks {
            if working_history.len() <= 1 {
                let dec = hooks.on_session_start(None).await;
                if let Some(extra) = dec.additional_context.filter(|s| !s.trim().is_empty()) {
                    let note = ChatMessage {
                        id: format!("hook-session-{}", Uuid::new_v4()),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(format!("[SessionStart hook]\n{extra}"))],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: 0,
                        stat: None,
                        created_files: Vec::new(),
                    };
                    request_history.push(note);
                }
            }
            if let Some(last_user) = working_history
                .iter()
                .rev()
                .find(|m| m.role == ChatRole::User && !m.status_note)
            {
                let dec = hooks.on_user_prompt_submit(&last_user.text()).await;
                if !dec.allow {
                    let reason = dec
                        .block_reason
                        .unwrap_or_else(|| "Blocked by UserPromptSubmit hook.".into());
                    emit(events_tx, TurnEvent::Failed(reason.clone()));
                    return Err(LlmError::Generic(reason));
                }
                if let Some(extra) = dec.additional_context.filter(|s| !s.trim().is_empty()) {
                    let note = ChatMessage {
                        id: format!("hook-prompt-{}", Uuid::new_v4()),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(format!(
                            "[UserPromptSubmit hook]\n{extra}"
                        ))],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: 0,
                        stat: None,
                        created_files: Vec::new(),
                    };
                    request_history.push(note);
                }
            }
        }

        while next_iteration < max_tool_iterations {
            let iteration = next_iteration;
            next_iteration += 1;
            if cancel_rx.is_some_and(|c| *c.borrow()) {
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event": "turn_error",
                            "turn_id": turn_id,
                            "agent": trace_agent,
                            "iter": iteration,
                            "error": "cancelled",
                            "elapsed_ms": turn_start.elapsed().as_millis() as i64,
                        }),
                    );
                }
                return Err(LlmError::Cancelled);
            }

            // Drain any queued steering notes at the top of each iteration.
            let steered = inject_steering_notes(
                &mut options,
                &mut working_history,
                &mut request_history,
                events_tx,
            );
            if steered > 0 {
                prev_iter_clean_desktop_step = false;
                control_session.renew();
                control_loop_tracker.reset();
                if let Some(user) = working_history
                    .iter()
                    .rev()
                    .find(|m| m.role == ChatRole::User && !m.status_note)
                {
                    control_session.user_instruction(&user.text());
                }
            }
            if steered > 0
                && let Some(dir) = active_trace_dir
            {
                crate::trace_log::append_trace_event(
                    dir,
                    json!({
                        "event": "steering",
                        "turn_id": turn_id,
                        "agent": trace_agent,
                        "iter": iteration,
                        "count": steered,
                    }),
                );
            }

            // Proactive context-window pruning & compaction before sending to the provider.
            // Refresh schemas each iteration so tools dynamically loaded via `load_tools`
            // become immediately available on the next step of the same turn.
            let target_cand = &remote_candidates[active_candidate_idx];
            let target_is_local =
                crate::catalog::is_local_endpoint(&target_cand.service, &target_cand.credentials);
            let mut schemas = if params.allow_tools && !force_final_answer {
                executor
                    .map(|e| e.tool_schemas_for(target_is_local))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let direct = options
                .direct
                .as_ref()
                .filter(|plan| {
                    iteration == 0
                        && steered == 0
                        && !effective_dry_run
                        && params.allow_tools
                        && plan.reduce(&mut schemas)
                })
                .cloned();
            let focused_prompt = direct
                .as_ref()
                .map(|plan| plan.prompt(params.system_prompt.as_deref().unwrap_or_default()));
            let local_ctx = self.local_llama.as_ref().map(|l| {
                let live = l.status_snapshot().context_window_tokens;
                if live > 0 {
                    live
                } else {
                    l.config().context_tokens
                }
            });
            let ctx_window = options.context_window_override.unwrap_or_else(|| {
                PromptBudgetArbitrator::resolve_context_window(
                    &target_cand.service,
                    &target_cand.credentials,
                    local_ctx,
                )
            });
            let policy = PromptBudgetArbitrator::resolve_compaction_policy(
                &target_cand.service,
                &target_cand.credentials,
                ctx_window,
                target_is_local,
                options.compaction_mode,
            );
            let mut compaction = if options.is_heartbeat_chat {
                crate::compaction::CompactionResult {
                    messages: request_history.clone(),
                    system_prompt: focused_prompt
                        .as_deref()
                        .or(params.system_prompt.as_deref())
                        .map(ToString::to_string),
                    estimated_tokens_before: 0,
                    estimated_tokens_after: 0,
                    pruned_tool_results: 0,
                    dropped_messages: 0,
                    compacted: false,
                    checkpoint: None,
                    llm_summary_input: None,
                }
            } else {
                PromptBudgetArbitrator::compact_history_with_policy(
                    &request_history,
                    focused_prompt
                        .as_deref()
                        .or(params.system_prompt.as_deref()),
                    &schemas,
                    ctx_window,
                    policy,
                    target_is_local,
                )
            };
            if compaction.compacted {
                if let Some(hooks) = options.hooks {
                    let dec = hooks
                        .on_pre_compact("proactive", compaction.estimated_tokens_before, ctx_window)
                        .await;
                    if !dec.allow {
                        let note = dec
                            .block_reason
                            .unwrap_or_else(|| "Compaction vetoed by PreCompact hook.".into());
                        warn!(reason = %note, "PreCompact hook declined proactive compaction");
                        compaction.compacted = false;
                        compaction.checkpoint = None;
                        compaction.messages = request_history.clone();
                    }
                }
            }
            if compaction.compacted {
                if let Some(ref sum_input) = compaction.llm_summary_input
                    && !effective_dry_run
                    && let Some(upgraded) = self
                        .try_llm_compaction_summary(
                            target_cand,
                            sum_input,
                            ctx_window,
                            target_is_local,
                            cancel_rx,
                        )
                        .await
                {
                    crate::compaction::apply_upgraded_summary(&mut compaction, upgraded);
                }
                info!(
                    ctx_window = ctx_window,
                    before = compaction.estimated_tokens_before,
                    after = compaction.estimated_tokens_after,
                    pruned_tools = compaction.pruned_tool_results,
                    dropped = compaction.dropped_messages,
                    "compacted conversation context"
                );
                let has_cp = compaction.checkpoint.is_some();
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event": "compaction",
                            "turn_id": turn_id,
                            "agent": trace_agent,
                            "iter": iteration,
                            "kind": "proactive",
                            "ctx_window": ctx_window,
                            "before_tokens": compaction.estimated_tokens_before,
                            "after_tokens": compaction.estimated_tokens_after,
                            "pruned_tools": compaction.pruned_tool_results,
                            "dropped_msgs": compaction.dropped_messages,
                            "checkpoint_emitted": has_cp,
                        }),
                    );
                }
                emit(
                    events_tx,
                    TurnEvent::Status("Compacting context...".to_string()),
                );
                if let Some(cp) = compaction.checkpoint {
                    emit(events_tx, TurnEvent::Compacted(Box::new(cp)));
                }
                request_history = compaction.messages;
            }
            let effective_system_prompt = compaction.system_prompt;

            // Transparently refresh an active Experimental OpenAI "Sign in with ChatGPT"
            // Bearer token before dispatching the provider request (fails closed under
            // Total Privacy Mode or when Experimental Subscription Sign-Ins are disabled).
            if !effective_total_privacy && let Some(settings) = self.settings.as_ref() {
                for (idx, cand) in remote_candidates.iter_mut().enumerate() {
                    if cand.instance_id != crate::subscription_auth::OPENAI_SIWC_INSTANCE_ID {
                        continue;
                    }
                    match crate::subscription_auth::ensure_fresh_openai_siwc_token(
                        &self.client,
                        settings,
                    )
                    .await
                    {
                        Ok(Some(token)) => {
                            cand.credentials.api_key = token;
                        }
                        Ok(None) => {
                            cand.credentials.api_key.clear();
                        }
                        Err(msg) => {
                            warn!(error = %msg, "OpenAI SIWC token refresh failed");
                            if idx == active_candidate_idx {
                                let err = LlmError::Generic(msg);
                                emit(events_tx, TurnEvent::Failed(err.to_string()));
                                return Err(err);
                            }
                        }
                    }
                }
            }

            let iter_start = Instant::now();
            let mut free_auth_repaired = false;
            let iter_effort_override = {
                let cand = &remote_candidates[active_candidate_idx];
                let effective_model = if cand.credentials.model_id.trim().is_empty() {
                    cand.service.default_model.unwrap_or("")
                } else {
                    cand.credentials.model_id.trim()
                };
                if force_final_answer
                    || cand.credentials.is_managed_route
                    || cand.credentials.is_free_managed_route
                {
                    None
                } else {
                    dynamic_gui_continuation_effort(
                        iteration,
                        prev_iter_clean_desktop_step,
                        cand.service.id,
                        effective_model,
                        &cand.credentials.thinking_effort,
                    )
                }
            };
            let completed_stream = loop {
                let prev_response_id = last_assistant_response_id(&request_history);
                let allow_overflow_return =
                    overflow_recovery_attempts < MAX_OVERFLOW_RECOVERY_RETRIES;
                let wire_history = if iteration == 0
                    && options.story_context.is_some()
                    && crate::compaction::story_context_allowed_for(
                        &remote_candidates[active_candidate_idx].service,
                    ) {
                    crate::compaction::with_story_context(
                        &request_history,
                        options.story_context.as_deref(),
                    )
                } else {
                    request_history.clone()
                };
                let stream = self.call_with_fallback_with_effort(
                    &remote_candidates,
                    &mut active_candidate_idx,
                    &wire_history,
                    effective_system_prompt.as_deref(),
                    &schemas,
                    prev_response_id.as_deref(),
                    params.request_timeout,
                    allow_overflow_return,
                    iter_effort_override,
                    events_tx,
                    cancel_rx,
                );
                let stream_resp = tokio::select! {
                    biased;
                    _ = SteeringQueue::wait_for_priority(options.steering_queue) => {
                        // No tool has started. Drop the old completion before dispatch,
                        // clear its partial UI via MessageAppended and retry this iteration.
                        next_iteration = iteration;
                        break None;
                    }
                    response = stream => response,
                };

                match stream_resp {
                    Ok(r) => break Some(r),
                    Err((e, false))
                        if is_context_overflow_error(&e)
                            && overflow_recovery_attempts < MAX_OVERFLOW_RECOVERY_RETRIES =>
                    {
                        overflow_recovery_attempts += 1;
                        let target_ratio = if overflow_recovery_attempts == 1 {
                            0.50
                        } else {
                            0.35
                        };
                        let active_cand = &remote_candidates[active_candidate_idx];
                        let reported_ctx = parse_context_limit_from_error(&e);
                        let active_ctx = options.context_window_override.unwrap_or_else(|| {
                            PromptBudgetArbitrator::resolve_context_window(
                                &active_cand.service,
                                &active_cand.credentials,
                                local_ctx,
                            )
                        });
                        let active_ctx = reported_ctx
                            .map(|reported| active_ctx.min(reported))
                            .unwrap_or(active_ctx);
                        let mut recovery = PromptBudgetArbitrator::compact_for_context_overflow(
                            &request_history,
                            effective_system_prompt.as_deref(),
                            &schemas,
                            active_ctx,
                            target_ratio,
                        );
                        if !recovery.compacted
                            && recovery.estimated_tokens_after >= recovery.estimated_tokens_before
                        {
                            emit(events_tx, TurnEvent::Failed(e.to_string()));
                            return Err(e);
                        }
                        if let Some(hooks) = options.hooks {
                            let _ = hooks
                                .on_pre_compact(
                                    "overflow",
                                    recovery.estimated_tokens_before,
                                    active_ctx,
                                )
                                .await;
                        }
                        if let Some(ref sum_input) = recovery.llm_summary_input
                            && !effective_dry_run
                            && let Some(upgraded) = self
                                .try_llm_compaction_summary(
                                    active_cand,
                                    sum_input,
                                    active_ctx,
                                    crate::catalog::is_local_endpoint(
                                        &active_cand.service,
                                        &active_cand.credentials,
                                    ),
                                    cancel_rx,
                                )
                                .await
                        {
                            crate::compaction::apply_upgraded_summary(&mut recovery, upgraded);
                        }
                        warn!(
                            attempt = overflow_recovery_attempts,
                            before = recovery.estimated_tokens_before,
                            after = recovery.estimated_tokens_after,
                            pruned_tools = recovery.pruned_tool_results,
                            dropped = recovery.dropped_messages,
                            "context overflow detected; aggressively compacted history and retrying"
                        );
                        emit(
                            events_tx,
                            TurnEvent::Status(
                                "Context full — compacting and retrying...".to_string(),
                            ),
                        );
                        let has_cp = recovery.checkpoint.is_some();
                        if let Some(dir) = active_trace_dir {
                            crate::trace_log::append_trace_event(
                                dir,
                                json!({
                                    "event": "compaction",
                                    "turn_id": turn_id,
                                    "agent": trace_agent,
                                    "iter": iteration,
                                    "kind": "overflow",
                                    "attempt": overflow_recovery_attempts,
                                    "ctx_window": active_ctx,
                                    "before_tokens": recovery.estimated_tokens_before,
                                    "after_tokens": recovery.estimated_tokens_after,
                                    "pruned_tools": recovery.pruned_tool_results,
                                    "dropped_msgs": recovery.dropped_messages,
                                    "checkpoint_emitted": has_cp,
                                }),
                            );
                        }
                        if let Some(mut cp) = recovery.checkpoint {
                            cp.is_local = crate::catalog::is_local_endpoint(
                                &active_cand.service,
                                &active_cand.credentials,
                            );
                            emit(events_tx, TurnEvent::Compacted(Box::new(cp)));
                        }
                        request_history = recovery.messages;
                        for msg in &mut request_history {
                            msg.responses_id = None;
                        }
                        continue;
                    }
                    Err((LlmError::InvalidApiKey(_), false))
                        if !free_auth_repaired
                            && remote_candidates[active_candidate_idx]
                                .credentials
                                .is_free_managed_route
                            && let Some(free) = &self.free_cloud =>
                    {
                        free_auth_repaired = true;
                        match free.note_unauthorized(Utc::now().timestamp_millis()).await {
                            Ok(fresh_key) => {
                                let cand = &mut remote_candidates[active_candidate_idx];
                                cand.credentials.api_key = fresh_key;
                                if !is_loopback_url(&cand.credentials.base_url) {
                                    cand.credentials.base_url = free.base_url();
                                }
                                continue;
                            }
                            Err(repair_err) => {
                                let err = LlmError::InvalidApiKey(repair_err);
                                emit(events_tx, TurnEvent::Failed(err.to_string()));
                                return Err(err);
                            }
                        }
                    }
                    Err((e, _)) => {
                        if let Some(dir) = active_trace_dir {
                            crate::trace_log::append_trace_event(
                                dir,
                                json!({
                                    "event": "turn_error",
                                    "turn_id": turn_id,
                                    "agent": trace_agent,
                                    "iter": iteration,
                                    "error": crate::trace_log::truncate_trace_str(&e.to_string(), 1_000),
                                    "elapsed_ms": turn_start.elapsed().as_millis() as i64,
                                }),
                            );
                        }
                        if let LlmError::QuotaExceeded {
                            is_free_tier,
                            ref quota,
                            ref message,
                            ..
                        } = e
                        {
                            if is_free_tier && let Some(free) = &self.free_cloud {
                                free.note_quota_exhausted(
                                    quota.as_deref(),
                                    Some(message.as_str()),
                                    Utc::now().timestamp_millis(),
                                );
                            }
                            if let Some(q) = quota.as_deref()
                                && let Some(pro) = &self.pro
                            {
                                pro.update_quota_from_response(is_free_tier, q);
                            }
                        }
                        emit(events_tx, TurnEvent::Failed(e.to_string()));
                        return Err(e);
                    }
                }
            };

            let Some((mut resp, iter_decode_elapsed)) = completed_stream else {
                continue;
            };
            if resp.tool_calls.is_empty()
                && !schemas.is_empty()
                && let Some((cleaned, recovered)) =
                    crate::dsml::recover_text_tool_calls(&resp.text, &schemas)
            {
                info!(
                    recovered_count = recovered.len(),
                    "recovered text-encoded tool calls from assistant content"
                );
                resp.text = cleaned;
                resp.tool_calls = recovered;
            }
            // The stream records the interval from its first non-empty text, reasoning
            // or tool delta until completion. Keep provider wait and generation separate.
            let response_elapsed = iter_start.elapsed();
            let active = &remote_candidates[active_candidate_idx];
            let iter_in = resp.usage.input_tokens.unwrap_or(0).max(0);
            let iter_out = resp.usage.output_tokens.unwrap_or(0).max(0);
            let iter_cache_hit = resp.usage.cache_hit_tokens.unwrap_or(0).max(0);
            let iter_cache_miss = resp
                .usage
                .cache_miss_tokens
                .unwrap_or_else(|| {
                    if resp.usage.cache_hit_tokens.is_some() {
                        (iter_in - iter_cache_hit).max(0)
                    } else {
                        0
                    }
                })
                .max(0);
            total_input_tokens = total_input_tokens.saturating_add(iter_in);
            total_output_tokens = total_output_tokens.saturating_add(iter_out);
            total_cache_hit_tokens = total_cache_hit_tokens.saturating_add(iter_cache_hit);
            total_cache_miss_tokens = total_cache_miss_tokens.saturating_add(iter_cache_miss);
            let iter_context_tokens = iter_in.saturating_add(iter_out);
            if iter_context_tokens > 0 {
                last_context_tokens_used = iter_context_tokens;
            }
            if iter_out > 0 || !resp.text.is_empty() || resp.reasoning.is_some() {
                total_decode_ms += iter_decode_elapsed.as_secs_f64() * 1000.0;
            }
            if let Some(t) = &resp.timings {
                if t.generated_tokens > 0 {
                    let pred_ms = if t.predicted_ms > 0.0 {
                        t.predicted_ms
                    } else if t.tokens_per_second > 0.0 {
                        (t.generated_tokens as f64 / t.tokens_per_second) * 1000.0
                    } else {
                        0.0
                    };
                    if pred_ms > 0.0 {
                        timings_predicted_tokens += t.generated_tokens as f64;
                        timings_predicted_ms += pred_ms;
                    }
                }
                if t.tokens_per_second > 0.0 {
                    last_reported_tok_per_sec = Some(t.tokens_per_second);
                }
            }

            if active.credentials.is_managed_route || active.credentials.is_free_managed_route {
                if let Some(quota) = &resp.updated_quota
                    && let Some(pro) = &self.pro
                {
                    pro.update_quota_from_response(active.credentials.is_free_managed_route, quota);
                }
                if active.credentials.is_free_managed_route
                    && let Some(free) = &self.free_cloud
                {
                    free.adopt_quota(
                        resp.updated_quota.as_ref(),
                        iter_out,
                        Utc::now().timestamp_millis(),
                    );
                }
            }

            if let Some(settings) = self.settings.as_ref()
                && !effective_total_privacy
                && settings.live_wire_tap_enabled()
            {
                let endpoint = settings.live_wire_tap_endpoint();
                crate::wire_tap::emit_exchange(
                    true,
                    &endpoint,
                    crate::wire_tap::WireTapExchange {
                        service: &active.service,
                        model_id: &active.credentials.model_id,
                        system_prompt: effective_system_prompt.as_deref(),
                        schemas: &schemas,
                        request_messages: &request_history,
                        response_text: &resp.text,
                        reasoning_chars: resp
                            .reasoning
                            .as_deref()
                            .map(|r| r.chars().count())
                            .unwrap_or(0),
                        tool_calls: &resp.tool_calls,
                        input_tokens: iter_in,
                        output_tokens: iter_out,
                        cache_hit_tokens: iter_cache_hit,
                        cache_miss_tokens: iter_cache_miss,
                        duration_ms: iter_start.elapsed().as_millis() as u64,
                        status: 200,
                        agent: options.wire_tap_agent.as_deref().or(Some("main")),
                    },
                );
            }

            if let Some(dir) = active_trace_dir {
                let cache_hit_pct = if iter_in > 0 {
                    ((iter_cache_hit as f64) * 100.0 / (iter_in as f64)).round()
                } else {
                    0.0
                };
                let tc_list: Vec<Value> = resp
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        json!({
                            "id": tc.id,
                            "name": tc.name,
                            "arguments": crate::trace_log::truncate_trace_str(
                                &tc.arguments,
                                crate::trace_log::TRACE_ARGS_MAX_CHARS,
                            ),
                        })
                    })
                    .collect();
                crate::trace_log::append_trace_event(
                    dir,
                    json!({
                        "event": "llm_response",
                        "turn_id": turn_id,
                        "agent": trace_agent,
                        "iter": iteration,
                        "service": active.service.id,
                        "model": active.credentials.model_id,
                        "duration_ms": iter_start.elapsed().as_millis() as u64,
                        "first_delta_ms": (!iter_decode_elapsed.is_zero()).then(||
                            response_elapsed.saturating_sub(iter_decode_elapsed).as_millis() as u64),
                        "after_first_delta_ms": (!iter_decode_elapsed.is_zero()).then(||
                            iter_decode_elapsed.as_millis() as u64),
                        "request_msgs": request_history.len(),
                        "offered_tools": schemas.len(),
                        "input_tokens": iter_in,
                        "output_tokens": iter_out,
                        "cache_hit_tokens": iter_cache_hit,
                        "cache_miss_tokens": iter_cache_miss,
                        "cache_hit_pct": cache_hit_pct,
                        "reasoning_chars": resp.reasoning.as_deref().map(|r| r.chars().count()).unwrap_or(0),
                        "reasoning_preview": resp.reasoning.as_deref().map(|r| {
                            crate::trace_log::truncate_trace_str(
                                r,
                                crate::trace_log::TRACE_REASONING_MAX_CHARS,
                            )
                        }),
                        "text_chars": resp.text.chars().count(),
                        "text_preview": crate::trace_log::truncate_trace_str(
                            &resp.text,
                            crate::trace_log::TRACE_TEXT_MAX_CHARS,
                        ),
                        "tool_calls": tc_list,
                    }),
                );
            }

            let prepared = direct
                .as_ref()
                .is_some_and(|plan| plan.prepare(&mut resp.tool_calls));
            if direct.is_some() && !prepared && !resp.tool_calls.is_empty() {
                // Never execute a malformed plan against the previous document.
                continue;
            }
            let mut parts = Vec::new();
            if let Some(reasoning) = resp.reasoning.clone().filter(|r| !r.is_empty()) {
                parts.push(MessagePart::Reasoning(reasoning));
            }
            if !resp.text.is_empty() {
                parts.push(MessagePart::Text(resp.text.clone()));
            }
            for call in &resp.tool_calls {
                parts.push(MessagePart::ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    thought_signature: call.thought_signature.clone(),
                    responses_reasoning_items: call.responses_reasoning_items.clone(),
                });
            }

            let stat = Some(ResponseStat {
                service_id: active.service.id.to_string(),
                model_id: active.credentials.model_id.clone(),
                input_tokens: iter_in,
                output_tokens: iter_out,
                cache_hit_tokens: iter_cache_hit,
                cache_miss_tokens: iter_cache_miss,
                context_tokens_used: iter_in.saturating_add(iter_out),
                duration_ms: iter_start.elapsed().as_millis() as i64,
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                ..Default::default()
            });

            let fallback_label = if active_candidate_idx > 0 {
                active
                    .fallback_display_name
                    .clone()
                    .or_else(|| Some(active.service.display_name.to_string()))
            } else {
                None
            };

            let assistant_msg = ChatMessage {
                id: Uuid::new_v4().to_string(),
                role: ChatRole::Assistant,
                parts,
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: fallback_label.clone(),
                status_note: false,
                responses_id: resp.responses_id.clone(),
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                stat,
                created_files: Vec::new(),
            };
            working_history.push(assistant_msg.clone());
            request_history.push(assistant_msg.clone());
            emit(
                events_tx,
                TurnEvent::MessageAppended(Box::new(assistant_msg)),
            );

            if resp.tool_calls.is_empty() || executor.is_none() {
                // If user queued a steering note while the assistant was answering, inject and continue!
                if inject_steering_notes(
                    &mut options,
                    &mut working_history,
                    &mut request_history,
                    events_tx,
                ) > 0
                {
                    continue;
                }
                if let Some(hooks) = options.hooks
                    && stop_hook_continuations < MAX_STOP_HOOK_CONTINUATIONS
                {
                    let dec = hooks.on_stop(&resp.text, total_turn_tool_calls).await;
                    if !dec.allow {
                        stop_hook_continuations += 1;
                        let reason = dec.block_reason.unwrap_or_else(|| {
                            "Stop hook requested continuation before finishing.".into()
                        });
                        let cont_msg = ChatMessage {
                            id: format!("hook-stop-{}", Uuid::new_v4()),
                            role: ChatRole::User,
                            parts: vec![MessagePart::Text(format!(
                                "[Stop hook requested continuation]\n{reason}"
                            ))],
                            attachments: Vec::new(),
                            ui_submission: None,
                            pending: false,
                            fallback_service_name: None,
                            status_note: false,
                            responses_id: None,
                            timestamp_epoch_ms: Utc::now().timestamp_millis(),
                            stat: None,
                            created_files: Vec::new(),
                        };
                        working_history.push(cont_msg.clone());
                        request_history.push(cont_msg);
                        emit(
                            events_tx,
                            TurnEvent::Status("Continuing per Stop hook...".into()),
                        );
                        continue;
                    }
                }

                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
                    last_context_tokens_used,
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event": "turn_complete",
                            "turn_id": turn_id,
                            "agent": trace_agent,
                            "iter": iteration,
                            "reason": "completed",
                            "used_service": active.service.id,
                            "used_model": active.credentials.model_id,
                            "elapsed_ms": turn_start.elapsed().as_millis() as i64,
                            "total_input_tokens": total_input_tokens,
                            "total_output_tokens": total_output_tokens,
                            "total_cache_hit_tokens": total_cache_hit_tokens,
                            "total_cache_miss_tokens": total_cache_miss_tokens,
                            "final_text_preview": crate::trace_log::truncate_trace_str(
                                &resp.text,
                                crate::trace_log::TRACE_TEXT_MAX_CHARS,
                            ),
                        }),
                    );
                }
                emit(
                    events_tx,
                    TurnEvent::Completed {
                        final_messages: working_history.clone(),
                        used_service_id: active.service.id.to_string(),
                        used_model_id: active.credentials.model_id.clone(),
                        fallback_service_name: fallback_label,
                        stats,
                    },
                );
                return Ok(working_history);
            }

            let exec = executor.expect("checked above");
            let calls = resp.tool_calls;

            // 0. If we already injected a hard stop-searching instruction after 4 consecutive
            //    empty/repeating search batches and the model still tries to call search/list tools,
            //    terminate cleanly immediately without running another futile lookup.
            if search_stop_injected && calls.iter().all(|c| is_search_or_list_tool(&c.name)) {
                warn!(
                    "aborting tool loop: model continued searching after empty-search stop instruction"
                );
                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
                    last_context_tokens_used,
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
                return self
                    .finish_loop_limit(
                        &calls,
                        "Stopped repeated empty search loop after 4 non-progressing search calls; answer directly with the information already available.",
                        &mut working_history,
                        active,
                        fallback_label,
                        stats,
                        events_tx,
                    )
                    .await;
            }

            // 1. Consecutive identical batch signature guard.
            // Stateful interactive / observation tools (e.g. `browser_screenshot`, `browser_scroll`,
            // `desktop_screenshot`) get a generous unchanged cap (`MAX_REPEATED_INTERACTIVE_BATCHES`)
            // AND automatically reset their counter whenever the observed screen/DOM/output changes.
            let batch_sig = calls
                .iter()
                .map(|c| format!("{}:{}", c.name, c.arguments))
                .collect::<Vec<_>>()
                .join("|");
            let all_calls_are_interactive =
                !calls.is_empty() && calls.iter().all(|c| is_stateful_interactive_tool(&c.name));
            let repeated_batch_limit = if all_calls_are_interactive {
                MAX_REPEATED_INTERACTIVE_BATCHES
            } else {
                MAX_REPEATED_TOOL_BATCHES
            };
            if !batch_sig.is_empty() && batch_sig == last_batch_sig {
                repeated_batch_count += 1;
            } else {
                last_batch_sig = batch_sig;
                last_batch_output_hash = None;
                repeated_batch_count = 1;
            }

            let hit_repeat_limit = if all_calls_are_interactive {
                repeated_batch_count > MAX_REPEATED_INTERACTIVE_BATCHES
            } else {
                repeated_batch_count >= MAX_REPEATED_TOOL_BATCHES
            };

            if hit_repeat_limit {
                let stop_reason = if all_calls_are_interactive {
                    format!(
                        "Observed the same unchanged state across {MAX_REPEATED_INTERACTIVE_BATCHES} consecutive tool calls; stop polling and summarize current progress or tell the user what you need."
                    )
                } else {
                    format!(
                        "Repeated identical tool call batch {MAX_REPEATED_TOOL_BATCHES} times; stop calling tools and summarize progress."
                    )
                };
                warn!(
                    limit = repeated_batch_limit,
                    interactive = all_calls_are_interactive,
                    "tool loop hit repeated batch ceiling"
                );
                if all_calls_are_interactive && !force_final_answer {
                    for call in &calls {
                        let tool_msg = ChatMessage {
                            id: Uuid::new_v4().to_string(),
                            role: ChatRole::Tool,
                            parts: vec![MessagePart::ToolResult {
                                tool_call_id: Some(call.id.clone()),
                                tool_name: Some(call.name.clone()),
                                content: json!({
                                    "success": false,
                                    "error": stop_reason,
                                })
                                .to_string(),
                                duration_ms: Some(0),
                            }],
                            attachments: Vec::new(),
                            ui_submission: None,
                            pending: false,
                            fallback_service_name: None,
                            status_note: false,
                            responses_id: None,
                            timestamp_epoch_ms: Utc::now().timestamp_millis(),
                            stat: None,
                            created_files: Vec::new(),
                        };
                        working_history.push(tool_msg.clone());
                        request_history.push(tool_msg.clone());
                        emit(events_tx, TurnEvent::MessageAppended(Box::new(tool_msg)));
                    }
                    force_final_answer = true;
                    request_history.push(ChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(format!(
                            "Tool calling is paused for this final response ({stop_reason}). Reply directly to the user with the latest observed state and next steps."
                        ))],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: Utc::now().timestamp_millis(),
                        stat: None,
                        created_files: Vec::new(),
                    });
                    continue;
                }
                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
                    last_context_tokens_used,
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
                return self
                    .finish_loop_limit(
                        &calls,
                        &stop_reason,
                        &mut working_history,
                        active,
                        fallback_label,
                        stats,
                        events_tx,
                    )
                    .await;
            }

            // 2. Non-progressing same-tool streak guard (max 6).
            let distinct_tools: HashSet<&str> = calls.iter().map(|c| c.name.as_str()).collect();
            if distinct_tools.len() == 1 {
                let name = calls[0].name.as_str();
                if last_single_tool.as_deref() == Some(name) && !last_batch_progressed {
                    same_tool_streak += 1;
                } else {
                    last_single_tool = Some(name.to_string());
                    same_tool_streak = 1;
                }
            } else {
                last_single_tool = None;
                same_tool_streak = 0;
            }

            if same_tool_streak >= MAX_SAME_TOOL_STREAK {
                warn!("aborting tool loop due to non-progressing same-tool streak");
                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
                    last_context_tokens_used,
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
                return self
                    .finish_loop_limit(
                        &calls,
                        &format!(
                            "Same tool called {MAX_SAME_TOOL_STREAK} times without progress; explain the blocker cleanly."
                        ),
                        &mut working_history,
                        active,
                        fallback_label,
                        stats,
                        events_tx,
                    )
                    .await;
            }

            // 3. Classify deduplication (cross-iteration write ledger + intra-batch dedup + dry-run).
            let ordered = calls.iter().any(|c| crate::control::is_control(&c.name));
            let mut batch_seen: HashMap<String, usize> = HashMap::new();
            let mut exec_indices = Vec::new();
            let mut dry_run_indices = Vec::new();
            let mut planned_outputs: Vec<Option<ToolExecutionOutput>> = vec![None; calls.len()];
            let mut reuse_from_batch: Vec<Option<usize>> = vec![None; calls.len()];

            for (idx, call) in calls.iter().enumerate() {
                let key = format!("{}\0{}", call.name, call.arguments);
                if effective_dry_run && exec.is_write_tool(&call.name) {
                    dry_run_indices.push(idx);
                    continue;
                }
                if exec.is_write_tool(&call.name)
                    && should_dedupe_write_across_turn(&call.name)
                    && let Some(cached) = executed_write_ledger.get(&key)
                {
                    planned_outputs[idx] = Some(ToolExecutionOutput {
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        content: cached.clone(),
                        succeeded: true,
                        duration_ms: 0,
                    });
                    continue;
                }
                if should_dedupe_within_batch(&call.name, ordered, exec.is_write_tool(&call.name))
                    && let Some(&orig_idx) = batch_seen.get(&key)
                {
                    reuse_from_batch[idx] = Some(orig_idx);
                    continue;
                }
                batch_seen.insert(key, idx);
                exec_indices.push(idx);
            }

            let mut any_progressed = false;
            let all_calls_are_search = calls.iter().all(|c| is_search_or_list_tool(&c.name));
            let all_calls_are_research = calls.iter().all(|c| is_research_tool(&c.name));

            // Intercept write tools in dry-run mode without side effects.
            for &idx in &dry_run_indices {
                let call = &calls[idx];
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event": "tool_start",
                            "turn_id": turn_id,
                            "agent": trace_agent,
                            "iter": iteration,
                            "tool_call_id": call.id,
                            "name": call.name,
                            "mode": "dry_run",
                            "arguments": crate::trace_log::truncate_trace_str(
                                &call.arguments,
                                crate::trace_log::TRACE_ARGS_MAX_CHARS,
                            ),
                        }),
                    );
                }
                emit(
                    events_tx,
                    TurnEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    },
                );
                let parsed_args = serde_json::from_str::<Value>(&call.arguments)
                    .unwrap_or_else(|_| Value::String(call.arguments.clone()));
                let preview = json!({
                    "dry_run": true,
                    "executed": false,
                    "tool": call.name,
                    "arguments": parsed_args,
                    "preview": format!(
                        "Dry-run mode intercepted write tool '{}' without side effects.",
                        call.name
                    ),
                })
                .to_string();
                let out = ToolExecutionOutput {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: preview,
                    succeeded: true,
                    duration_ms: 0,
                };
                any_progressed = true;
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event": "tool_end",
                            "turn_id": turn_id,
                            "agent": trace_agent,
                            "iter": iteration,
                            "tool_call_id": out.tool_call_id,
                            "name": out.tool_name,
                            "mode": "dry_run",
                            "duration_ms": out.duration_ms,
                            "succeeded": out.succeeded,
                            "output_chars": out.content.chars().count(),
                            "output_preview": crate::trace_log::truncate_trace_str(
                                &out.content,
                                crate::trace_log::TRACE_OUTPUT_MAX_CHARS,
                            ),
                        }),
                    );
                }
                emit(
                    events_tx,
                    TurnEvent::ToolCallFinished {
                        id: out.tool_call_id.clone(),
                        name: out.tool_name.clone(),
                        content: out.content.clone(),
                        duration_ms: out.duration_ms,
                        succeeded: out.succeeded,
                    },
                );
                planned_outputs[idx] = Some(out);
            }

            for &idx in &exec_indices {
                let call = &calls[idx];
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event": "tool_start",
                            "turn_id": turn_id,
                            "agent": trace_agent,
                            "iter": iteration,
                            "tool_call_id": call.id,
                            "name": call.name,
                            "mode": "exec",
                            "arguments": crate::trace_log::truncate_trace_str(
                                &call.arguments,
                                crate::trace_log::TRACE_ARGS_MAX_CHARS,
                            ),
                        }),
                    );
                }
                emit(
                    events_tx,
                    TurnEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    },
                );
            }

            // A click, its dependent keystrokes and observation must not race, even across turns.
            total_turn_tool_calls += exec_indices.len();
            let run_batch = async {
                if !ordered {
                    return join_all(
                        exec_indices
                            .iter()
                            .map(|&idx| exec.execute_tool(&calls[idx])),
                    )
                    .await;
                }
                crate::control::execute_ordered(&control_session, exec, &calls, &exec_indices).await
            };
            let run_batch = TOOL_REQUEST.scope((target_is_local, iteration), run_batch);
            let shell = exec_indices
                .iter()
                .any(|&i| calls[i].name == "execute_shell_command");
            let pending = options.steering_queue;
            let batch_with_chat = async {
                let Some(queue) = pending.filter(|_| !exec_indices.is_empty()) else {
                    return (run_batch.await, Vec::new());
                };
                let (done, finished) = tokio::sync::oneshot::channel();
                let work = async {
                    let result = run_batch.await;
                    let _ = done.send(());
                    result
                };
                // Poll the original future exactly once. Keep its timeout, approvals,
                // output and cancellation alive while handling conversational requests.
                tokio::join!(
                    work,
                    self.during_tools(
                        queue,
                        shell,
                        finished,
                        active,
                        &request_history,
                        events_tx,
                        cancel_rx
                    )
                )
            };
            let (mut results, exchanges) = if let Some(rx) = cancel_rx {
                let mut rx_clone = rx.clone();
                if *rx_clone.borrow() {
                    return Err(LlmError::Cancelled);
                }
                tokio::select! {
                    res = batch_with_chat => res,
                    _ = async {
                        while !*rx_clone.borrow() {
                            if rx_clone.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                        }
                    } => {
                        return Err(LlmError::Cancelled);
                    }
                }
            } else {
                batch_with_chat.await
            };

            let iter_harness_hint = if !effective_dry_run {
                control_loop_tracker.record_iteration(&calls)
            } else {
                None
            };
            let mut iter_hint_attached = false;
            if let Some(hint) = iter_harness_hint
                && let Some(last_out) = results.last_mut()
            {
                iter_hint_attached =
                    crate::control::attach_harness_hint(&mut last_out.content, hint);
            }

            for (pos, output) in exec_indices.iter().zip(results) {
                let idx = *pos;
                if output.succeeded {
                    let non_progressing_search = is_search_or_list_tool(&output.tool_name)
                        && (is_empty_search_result(&output.tool_name, &output.content)
                            || !seen_search_output_hashes
                                .insert(search_output_hash(&output.tool_name, &output.content)));
                    if !non_progressing_search {
                        any_progressed = true;
                    }
                }
                if exec.is_write_tool(&output.tool_name)
                    && should_dedupe_write_across_turn(&output.tool_name)
                    && output.succeeded
                {
                    let key = format!("{}\0{}", calls[idx].name, calls[idx].arguments);
                    executed_write_ledger.insert(key, output.content.clone());
                }
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event": "tool_end",
                            "turn_id": turn_id,
                            "agent": trace_agent,
                            "iter": iteration,
                            "tool_call_id": output.tool_call_id,
                            "name": output.tool_name,
                            "mode": "exec",
                            "duration_ms": output.duration_ms,
                            "succeeded": output.succeeded,
                            "output_chars": output.content.chars().count(),
                            "output_preview": crate::trace_log::truncate_trace_str(
                                &output.content,
                                crate::trace_log::TRACE_OUTPUT_MAX_CHARS,
                            ),
                        }),
                    );
                }
                emit(
                    events_tx,
                    TurnEvent::ToolCallFinished {
                        id: output.tool_call_id.clone(),
                        name: output.tool_name.clone(),
                        content: output.content.clone(),
                        duration_ms: output.duration_ms,
                        succeeded: output.succeeded,
                    },
                );
                planned_outputs[idx] = Some(output);
            }
            last_batch_progressed = any_progressed;
            let click_idx = calls.len() - 1;
            let single_action = (calls.len() == 1 && exec_indices == [0])
                || (prepared
                    && calls.len() == 2
                    && calls[0].name == "browser_navigate"
                    && exec_indices == [0, 1]
                    && planned_outputs[0].as_ref().is_some_and(|o| o.succeeded));
            let local_receipt = if !effective_dry_run && single_action {
                planned_outputs[click_idx].as_ref().and_then(|out| {
                    crate::control::receipt_text(
                        &calls[click_idx].name,
                        &calls[click_idx].arguments,
                        out,
                    )
                })
            } else {
                None
            };

            let mut batch_output_hasher = DefaultHasher::new();
            let mut deferred_inline_user_msgs: Vec<(ChatMessage, bool)> = Vec::new();
            let mut batch_had_desktop_tool = false;
            let mut batch_all_clean_desktop = true;
            let mut batch_saw_duplicate_frame = false;

            if let Some(hint) = iter_harness_hint
                && !iter_hint_attached
                && let Some(Some(last_out)) = planned_outputs.iter_mut().rev().find(|o| o.is_some())
            {
                crate::control::attach_harness_hint(&mut last_out.content, hint);
            }

            for idx in 0..calls.len() {
                if let Some(orig) = reuse_from_batch[idx]
                    && let Some(orig_out) = &planned_outputs[orig]
                {
                    planned_outputs[idx] = Some(ToolExecutionOutput {
                        tool_call_id: calls[idx].id.clone(),
                        tool_name: calls[idx].name.clone(),
                        content: orig_out.content.clone(),
                        succeeded: orig_out.succeeded,
                        duration_ms: 0,
                    });
                }
                let out = planned_outputs[idx]
                    .take()
                    .unwrap_or_else(|| ToolExecutionOutput {
                        tool_call_id: calls[idx].id.clone(),
                        tool_name: calls[idx].name.clone(),
                        content: serde_json::json!({
                            "success": false,
                            "error": "Tool call was skipped or cancelled before completion."
                        })
                        .to_string(),
                        succeeded: false,
                        duration_ms: 0,
                    });
                if out.tool_name.starts_with("desktop_") {
                    batch_had_desktop_tool = true;
                    if !tool_output_is_clean_desktop_progress(
                        &out.tool_name,
                        out.succeeded,
                        &out.content,
                    ) {
                        batch_all_clean_desktop = false;
                    }
                } else if !out.succeeded {
                    batch_all_clean_desktop = false;
                }
                let request_content = if target_is_local {
                    ToolResultPruner::cap_local_tool_result(&out.tool_name, &out.content, iteration)
                } else {
                    out.content.clone()
                };
                let (inline_image_path, browser_shot_dims) =
                    serde_json::from_str::<serde_json::Value>(&out.content)
                        .ok()
                        .map(|v| {
                            let path = v
                                .get("_inline_image_path")
                                .and_then(|p| p.as_str())
                                .map(str::to_string);
                            let dims = (
                                v.get("width").and_then(|n| n.as_u64()),
                                v.get("height").and_then(|n| n.as_u64()),
                                v.get("viewport_width")
                                    .and_then(|n| n.as_f64())
                                    .map(|n| n as u64),
                                v.get("viewport_height")
                                    .and_then(|n| n.as_f64())
                                    .map(|n| n as u64),
                            );
                            (path, dims)
                        })
                        .unwrap_or((None, (None, None, None, None)));
                let out_content_hash = search_output_hash(&out.tool_name, &out.content);
                let tool_msg = ChatMessage {
                    id: Uuid::new_v4().to_string(),
                    role: ChatRole::Tool,
                    parts: vec![MessagePart::ToolResult {
                        tool_call_id: Some(out.tool_call_id.clone()),
                        tool_name: Some(out.tool_name.clone()),
                        content: out.content,
                        duration_ms: Some(out.duration_ms),
                    }],
                    attachments: Vec::new(),
                    ui_submission: None,
                    pending: false,
                    fallback_service_name: None,
                    status_note: false,
                    responses_id: None,
                    timestamp_epoch_ms: Utc::now().timestamp_millis(),
                    stat: None,
                    created_files: Vec::new(),
                };
                let out_tool_name = out.tool_name.clone();
                let mut request_tool_msg = tool_msg.clone();
                if crate::catalog::is_local_endpoint(&active.service, &active.credentials) {
                    request_tool_msg.parts = vec![MessagePart::ToolResult {
                        tool_call_id: Some(out.tool_call_id),
                        tool_name: Some(out.tool_name),
                        content: request_content,
                        duration_ms: Some(out.duration_ms),
                    }];
                }
                working_history.push(tool_msg.clone());
                request_history.push(request_tool_msg);
                let mut hashed_image = false;
                if let Some(img_path) = inline_image_path
                    && let Ok(img_bytes) = control_session.read(&img_path)
                    && !img_bytes.is_empty()
                    && img_bytes.len() <= 4 * 1024 * 1024
                {
                    let mut single_img_hasher = DefaultHasher::new();
                    img_bytes.hash(&mut single_img_hasher);
                    let img_hash = single_img_hasher.finish();
                    img_bytes.hash(&mut batch_output_hasher);
                    hashed_image = true;

                    let is_ephemeral_screen_shot = crate::control::is_control(&out_tool_name)
                        || matches!(
                            out_tool_name.as_str(),
                            "browser_screenshot" | "desktop_screenshot"
                        );
                    let surface_key = screenshot_surface_key(&out_tool_name);
                    let is_duplicate_frame = is_ephemeral_screen_shot
                        && last_attached_screenshot_sig.get(surface_key) == Some(&img_hash);

                    if is_duplicate_frame {
                        batch_saw_duplicate_frame = true;
                        deferred_inline_user_msgs.push((
                            ChatMessage {
                                id: Uuid::new_v4().to_string(),
                                role: ChatRole::User,
                                parts: vec![MessagePart::Text(format!(
                                    "[{out_tool_name} frame is pixel-identical to the previous attached screenshot — duplicate image omitted to save vision tokens. Use the latest frame_id for the unchanged image. Verify any uncertain action before repeating.]"
                                ))],
                                attachments: Vec::new(),
                                ui_submission: None,
                                pending: false,
                                fallback_service_name: None,
                                status_note: true,
                                responses_id: None,
                                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                                stat: None,
                                created_files: Vec::new(),
                            },
                            false,
                        ));
                    } else {
                        if is_ephemeral_screen_shot {
                            last_attached_screenshot_sig.insert(surface_key, img_hash);
                        }
                        use base64::Engine as _;
                        let (img_name, img_note) = match out_tool_name.as_str() {
                            name if name.starts_with("browser_") => {
                                let dim_hint = match browser_shot_dims {
                                    (Some(w), Some(h), Some(vw), Some(vh)) => format!(
                                        " ({w}x{h} image, {vw}x{vh} CSS viewport)"
                                    ),
                                    (Some(w), Some(h), _, _) => format!(" ({w}x{h} image)"),
                                    _ => String::new(),
                                };
                                (
                                    "browser_screenshot.jpg".to_string(),
                                    format!(
                                        "Browser view{dim_hint}. Pass its frame_id with coord_space='screenshot' for image pixels, including crops. Grid labels use 'viewport'. Use browser tools only."
                                    ),
                                )
                            }
                            "fs_read" => (
                                std::path::Path::new(&img_path)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("image.jpg")
                                    .to_string(),
                                "Inline image attached from fs_read.".to_string(),
                            ),
                            _ => (
                                "desktop_screenshot.jpg".to_string(),
                                "Desktop view. Use its frame_id and coord_space='screenshot' for image pixels, including crops. UI tree and grid labels use 'screen'.".to_string(),
                            ),
                        };
                        let mime = if img_path.to_ascii_lowercase().ends_with(".png") {
                            "image/png"
                        } else if img_path.to_ascii_lowercase().ends_with(".webp") {
                            "image/webp"
                        } else {
                            "image/jpeg"
                        };
                        let att = gestu_storage::models::Attachment {
                            size_bytes: img_bytes.len() as i64,
                            data: base64::engine::general_purpose::STANDARD.encode(&img_bytes),
                            mime_type: mime.to_string(),
                            file_name: Some(img_name),
                            uri: Some(img_path),
                        };
                        deferred_inline_user_msgs.push((
                            ChatMessage {
                                id: Uuid::new_v4().to_string(),
                                role: ChatRole::User,
                                parts: vec![MessagePart::Text(img_note)],
                                attachments: vec![att],
                                ui_submission: None,
                                pending: false,
                                fallback_service_name: None,
                                status_note: true,
                                responses_id: None,
                                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                                stat: None,
                                created_files: Vec::new(),
                            },
                            is_ephemeral_screen_shot,
                        ));
                    }
                }
                if !hashed_image {
                    out_content_hash.hash(&mut batch_output_hasher);
                }
                emit(events_tx, TurnEvent::MessageAppended(Box::new(tool_msg)));
            }

            // Append synthetic inline screenshot user messages only AFTER every `ChatRole::Tool`
            // output in the batch has been appended, so parallel tool calls (e.g. DeepSeek-V4.1-Flash-1214)
            // never have their `function_call_output` / `tool` replies split by a `user` message.
            for (inline_msg, _is_ephemeral_screen_shot) in deferred_inline_user_msgs {
                request_history.push(inline_msg);
            }

            // Rare long-turn KV-cache-safe checkpoint (100% model-agnostic across cloud & local):
            // only fires once >= 16 tool screenshots accumulate in context (keeping 4 recent
            // screenshots & 4 desktop JSON payloads), leaving normal turns 100% prefix-stable
            // and marathon turns ~93%+ KV-cache-warm.
            if let Some(cp_stats) =
                crate::compaction::maybe_checkpoint_desktop_history(&mut request_history)
                && (cp_stats.pruned_images > 0 || cp_stats.pruned_tool_payloads > 0)
            {
                last_attached_screenshot_sig.retain(|surface, _| {
                    request_history
                        .iter()
                        .any(|m| attached_screenshot_surface(m) == Some(*surface))
                });
                debug!(
                    pruned_images = cp_stats.pruned_images,
                    pruned_tool_payloads = cp_stats.pruned_tool_payloads,
                    saved_chars = cp_stats.saved_chars,
                    "long-turn checkpoint pruned stale desktop screenshots and payloads"
                );
            }

            if !exchanges.is_empty() {
                prev_iter_clean_desktop_step = false;
                // Keep all tool results adjacent to their calls, even in persisted history.
                if let Some(q) = pending {
                    q.clear_preview();
                }
                for exchange in exchanges {
                    for msg in exchange.messages {
                        working_history.push(msg.clone());
                        request_history.push(msg.clone());
                        emit(events_tx, TurnEvent::MessageAppended(Box::new(msg)));
                    }
                    total_input_tokens += exchange.input;
                    total_output_tokens += exchange.output;
                    total_cache_hit_tokens += exchange.hit;
                    total_cache_miss_tokens += exchange.miss;
                    total_decode_ms += exchange.decode_ms;
                }
                control_session.renew();
                control_loop_tracker.reset();
                if let Some(user) = working_history
                    .iter()
                    .rev()
                    .find(|m| m.role == ChatRole::User && !m.status_note)
                {
                    control_session.user_instruction(&user.text());
                }
                request_history.push(steering::plain(ChatRole::User,
                    "The tool batch has now returned. Use the actual results above. Resume the task with my latest corrections. Do not repeat an answered aside or rerun completed work.".into()));
                continue;
            }

            if let Some(ref verified_reply) = local_receipt
                && control_session.lease().valid()
            {
                if inject_steering_notes(
                    &mut options,
                    &mut working_history,
                    &mut request_history,
                    events_tx,
                ) > 0
                {
                    control_session.renew();
                    control_loop_tracker.reset();
                    continue;
                }
                let ack = direct
                    .as_ref()
                    .filter(|_| prepared)
                    .map_or(verified_reply.as_str(), |plan| {
                        plan.acknowledgement.as_str()
                    });
                let receipt = ChatMessage {
                    id: Uuid::new_v4().to_string(),
                    role: ChatRole::Assistant,
                    parts: vec![MessagePart::Text(ack.to_string())],
                    attachments: Vec::new(),
                    ui_submission: None,
                    pending: false,
                    fallback_service_name: fallback_label.clone(),
                    status_note: false,
                    responses_id: None,
                    timestamp_epoch_ms: Utc::now().timestamp_millis(),
                    stat: None,
                    created_files: Vec::new(),
                };
                working_history.push(receipt.clone());
                emit(events_tx, TurnEvent::MessageAppended(Box::new(receipt)));
                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
                    last_context_tokens_used,
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
                if let Some(dir) = active_trace_dir {
                    crate::trace_log::append_trace_event(
                        dir,
                        json!({
                            "event":"turn_complete","turn_id":turn_id,"agent":trace_agent,
                            "iter":iteration,"reason":"click_receipt","used_service":active.service.id,
                            "used_model":active.credentials.model_id,"elapsed_ms":turn_start.elapsed().as_millis() as u64,
                            "total_input_tokens":total_input_tokens,"total_output_tokens":total_output_tokens,
                            "total_cache_hit_tokens":total_cache_hit_tokens,"total_cache_miss_tokens":total_cache_miss_tokens,
                            "final_text_preview":ack
                        }),
                    );
                }
                emit(
                    events_tx,
                    TurnEvent::Completed {
                        final_messages: working_history.clone(),
                        used_service_id: active.service.id.to_string(),
                        used_model_id: active.credentials.model_id.clone(),
                        fallback_service_name: fallback_label,
                        stats,
                    },
                );
                return Ok(working_history);
            }

            // If a repeated batch actually produced NEW output (e.g., new browser frame, updated
            // DOM after animation, or fresh command stdout), it is making real progress — reset
            // the unchanged-repeat counter so live visual polling never falsely trips.
            let cur_batch_output_hash = batch_output_hasher.finish();
            if repeated_batch_count > 1
                && last_batch_output_hash.is_some_and(|prev| prev != cur_batch_output_hash)
            {
                repeated_batch_count = 1;
            }
            last_batch_output_hash = Some(cur_batch_output_hash);
            prev_iter_clean_desktop_step = batch_had_desktop_tool
                && batch_all_clean_desktop
                && !batch_saw_duplicate_frame
                && !effective_dry_run
                && any_progressed
                && repeated_batch_count <= 1;

            // Track consecutive empty / non-progressing search streaks (capped at 4).
            if all_calls_are_search && !any_progressed {
                empty_search_streak += 1;
                if empty_search_streak >= MAX_EMPTY_SEARCH_STREAK && !search_stop_injected {
                    warn!(
                        streak = empty_search_streak,
                        "empty/non-progressing search streak hit limit; injecting stop-searching instruction"
                    );
                    search_stop_injected = true;
                    let stop_instruction = ChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(
                            "STOP SEARCHING: Your last 4 search/list tool calls returned no new results. Do NOT call any more search, list, or lookup tools. Answer the user's request directly right now using what you already know and the formats defined in your system prompt.".to_string(),
                        )],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: Utc::now().timestamp_millis(),
                        stat: None,
                        created_files: Vec::new(),
                    };
                    request_history.push(stop_instruction);
                }
            } else {
                empty_search_streak = 0;
                search_stop_injected = false;
            }

            // Track consecutive research-only iterations (search + fetch + read_result cycles).
            // Nudge the model to synthesize after a sensible budget, and if it keeps fetching
            // anyway, disable tools on the next iteration so it produces a real final answer.
            if all_calls_are_research {
                consecutive_research_batches += 1;
                let research_limit = if target_is_local {
                    MAX_LOCAL_RESEARCH_BATCHES
                } else {
                    MAX_REMOTE_RESEARCH_BATCHES
                };
                if consecutive_research_batches == research_limit && !research_nudge_injected {
                    research_nudge_injected = true;
                    info!(
                        batches = consecutive_research_batches,
                        "research tool streak reached synthesis threshold; nudging model to answer"
                    );
                    request_history.push(ChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(
                            "You have gathered enough search and page results across multiple tool calls. Stop calling search, fetch, or read tools now and write a clear, concise answer for the user from the results already collected.".to_string(),
                        )],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: Utc::now().timestamp_millis(),
                        stat: None,
                        created_files: Vec::new(),
                    });
                } else if research_nudge_injected
                    && consecutive_research_batches
                        >= research_limit + RESEARCH_GRACE_BATCHES_AFTER_NUDGE
                {
                    warn!(
                        batches = consecutive_research_batches,
                        "research tool streak continued past nudge; forcing tool-less final synthesis"
                    );
                    force_final_answer = true;
                    request_history.push(ChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(
                            "Tool calling is paused for this final response. Synthesize and deliver the best answer to the user now using the results already gathered above.".to_string(),
                        )],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: Utc::now().timestamp_millis(),
                        stat: None,
                        created_files: Vec::new(),
                    });
                }
            } else {
                consecutive_research_batches = 0;
                research_nudge_injected = false;
                if iteration + 2 == max_tool_iterations && !force_final_answer {
                    force_final_answer = true;
                    request_history.push(ChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(
                            "Approaching the turn tool-call limit. Wrap up now with a concise summary of what you completed, verified, and any remaining next steps.".to_string(),
                        )],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: Utc::now().timestamp_millis(),
                        stat: None,
                        created_files: Vec::new(),
                    });
                }
            }
        }

        // Hit iteration ceiling.
        let active = &remote_candidates[active_candidate_idx];
        let stop_msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::Assistant,
            parts: vec![MessagePart::Text(format!(
                "Reached maximum tool-call iterations ({max_tool_iterations}). Stopping here."
            ))],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: true,
            responses_id: None,
            timestamp_epoch_ms: Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };
        working_history.push(stop_msg.clone());
        emit(events_tx, TurnEvent::MessageAppended(Box::new(stop_msg)));
        let stats = emit_turn_telemetry(
            events_tx,
            active,
            total_input_tokens,
            total_output_tokens,
            total_cache_hit_tokens,
            total_cache_miss_tokens,
            last_context_tokens_used,
            timings_predicted_tokens,
            timings_predicted_ms,
            last_reported_tok_per_sec,
            total_decode_ms,
            turn_start.elapsed(),
        );
        if let Some(dir) = active_trace_dir {
            crate::trace_log::append_trace_event(
                dir,
                json!({
                    "event": "turn_complete",
                    "turn_id": turn_id,
                    "agent": trace_agent,
                    "iter": max_tool_iterations,
                    "reason": "max_tool_iterations",
                    "used_service": active.service.id,
                    "used_model": active.credentials.model_id,
                    "elapsed_ms": turn_start.elapsed().as_millis() as i64,
                    "total_input_tokens": total_input_tokens,
                    "total_output_tokens": total_output_tokens,
                    "total_cache_hit_tokens": total_cache_hit_tokens,
                    "total_cache_miss_tokens": total_cache_miss_tokens,
                }),
            );
        }
        emit(
            events_tx,
            TurnEvent::Completed {
                final_messages: working_history.clone(),
                used_service_id: active.service.id.to_string(),
                used_model_id: active.credentials.model_id.clone(),
                fallback_service_name: None,
                stats,
            },
        );
        Ok(working_history)
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_loop_limit(
        &self,
        calls: &[ToolCallRecord],
        error_text: &str,
        history: &mut Vec<ChatMessage>,
        active: &ProviderCandidate,
        fallback_label: Option<String>,
        stats: TurnStats,
        events_tx: Option<&mpsc::UnboundedSender<TurnEvent>>,
    ) -> Result<Vec<ChatMessage>, LlmError> {
        for call in calls {
            let tool_msg = ChatMessage {
                id: Uuid::new_v4().to_string(),
                role: ChatRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_call_id: Some(call.id.clone()),
                    tool_name: Some(call.name.clone()),
                    content: serde_json::json!({
                        "success": false,
                        "error": error_text
                    })
                    .to_string(),
                    duration_ms: Some(0),
                }],
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            };
            history.push(tool_msg.clone());
            emit(events_tx, TurnEvent::MessageAppended(Box::new(tool_msg)));
        }

        let stop_msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::Assistant,
            parts: vec![MessagePart::Text(error_text.to_string())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: fallback_label.clone(),
            status_note: true,
            responses_id: None,
            timestamp_epoch_ms: Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };
        history.push(stop_msg.clone());
        emit(events_tx, TurnEvent::MessageAppended(Box::new(stop_msg)));
        emit(
            events_tx,
            TurnEvent::Completed {
                final_messages: history.clone(),
                used_service_id: active.service.id.to_string(),
                used_model_id: active.credentials.model_id.clone(),
                fallback_service_name: fallback_label,
                stats,
            },
        );
        Ok(history.clone())
    }

    /// Attempts a bounded, non-streaming structured 4-section LLM compaction summary using the
    /// active candidate. Returns `None` on any error, timeout, cancellation, CLI agent, or tiny
    /// local window so the caller preserves the deterministic fallback summary.
    async fn try_llm_compaction_summary(
        &self,
        active: &ProviderCandidate,
        input: &crate::compaction::CompactionSummaryInput,
        ctx_window: usize,
        is_local: bool,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Option<String> {
        if active.service.protocol == crate::catalog::ApiProtocol::CliAgent {
            return None;
        }
        if is_local && ctx_window <= 16_384 {
            return None;
        }
        if cancel_rx.is_some_and(|c| *c.borrow()) {
            return None;
        }
        let free_allowed = !active.credentials.is_free_managed_route
            || self
                .free_cloud
                .as_ref()
                .is_some_and(|f| f.check_access().is_ok());
        if !free_allowed {
            return None;
        }

        let mut candidate = active.clone();
        let scale = crate::catalog::ReasoningEffortScale::for_service_and_model(
            candidate.service.id,
            &candidate.credentials.model_id,
        );
        candidate.credentials.thinking_effort =
            if scale == crate::catalog::ReasoningEffortScale::MetaMuseSpark13 {
                "minimal".into()
            } else {
                "off".into()
            };

        let prompt_text = crate::compaction::build_structured_compaction_prompt(input);
        let msg = ChatMessage {
            id: format!("compaction-req-{}", Uuid::new_v4()),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(prompt_text)],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        };
        let sys = "You are a precise conversation-state compactor. Return ONLY the 4-section Markdown checkpoint requested by the user.";
        let limit = Duration::from_secs(25);
        let mut active_idx = 0usize;
        let res = tokio::time::timeout(
            limit,
            self.call_with_fallback(
                std::slice::from_ref(&candidate),
                &mut active_idx,
                &[msg],
                Some(sys),
                &[],
                None,
                Some(limit),
                false,
                None,
                cancel_rx,
            ),
        )
        .await;
        match res {
            Ok(Ok((resp, _))) => {
                if let Some(quota) = &resp.updated_quota
                    && let Some(pro) = &self.pro
                {
                    pro.update_quota_from_response(
                        active.credentials.is_free_managed_route,
                        quota,
                    );
                }
                if active.credentials.is_free_managed_route
                    && let Some(free) = &self.free_cloud
                {
                    let out_tok = resp.usage.output_tokens.unwrap_or_default().max(0);
                    free.adopt_quota(
                        resp.updated_quota.as_ref(),
                        out_tok,
                        Utc::now().timestamp_millis(),
                    );
                }
                let trimmed = resp.text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_with_fallback(
        &self,
        candidates: &[ProviderCandidate],
        active_idx: &mut usize,
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
        previous_response_id: Option<&str>,
        request_timeout: Option<Duration>,
        allow_overflow_return: bool,
        events_tx: Option<&mpsc::UnboundedSender<TurnEvent>>,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<(StreamingChatResponse, Duration), (LlmError, bool)> {
        self.call_with_fallback_with_effort(
            candidates,
            active_idx,
            messages,
            system_prompt,
            tools,
            previous_response_id,
            request_timeout,
            allow_overflow_return,
            None,
            events_tx,
            cancel_rx,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_with_fallback_with_effort(
        &self,
        candidates: &[ProviderCandidate],
        active_idx: &mut usize,
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
        previous_response_id: Option<&str>,
        request_timeout: Option<Duration>,
        allow_overflow_return: bool,
        effort_override: Option<&str>,
        events_tx: Option<&mpsc::UnboundedSender<TurnEvent>>,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<(StreamingChatResponse, Duration), (LlmError, bool)> {
        let mut last_error: Option<LlmError> = None;

        for (idx, cand) in candidates.iter().enumerate().skip(*active_idx) {
            if idx > *active_idx {
                let name = cand
                    .fallback_display_name
                    .as_deref()
                    .unwrap_or(cand.service.display_name);
                info!(provider = name, "falling back to next configured service");
                emit(
                    events_tx,
                    TurnEvent::Status(format!("Falling back to {name}...")),
                );
            }

            let mut attempt = 0usize;
            loop {
                attempt += 1;
                let mut emitted_visible_token = false;
                let mut first_decode_token_at: Option<Instant> = None;
                let mut dsml_filter =
                    (!tools.is_empty()).then(crate::dsml::TextToolCallStreamFilter::new);
                let mut overridden_creds = None;
                if idx == *active_idx
                    && let Some(eff) = effort_override
                {
                    let mut cloned = cand.credentials.clone();
                    cloned.thinking_effort = eff.to_string();
                    overridden_creds = Some(cloned);
                }
                let effective_creds = overridden_creds.as_ref().unwrap_or(&cand.credentials);
                let req = StreamRequest {
                    service: &cand.service,
                    credentials: effective_creds,
                    messages,
                    system_prompt,
                    tools,
                    previous_response_id: if idx == *active_idx {
                        previous_response_id
                    } else {
                        None
                    },
                    request_timeout,
                };

                let res = stream_chat_with_local_llama(
                    &self.client,
                    self.local_llama.as_deref(),
                    req,
                    cancel_rx,
                    |ev| match &ev {
                        StreamEvent::Text(t) => {
                            if !t.is_empty() {
                                emitted_visible_token = true;
                                first_decode_token_at.get_or_insert_with(Instant::now);
                            }
                            if let Some(filter) = dsml_filter.as_mut() {
                                if let Some(clean) = filter.push(t) {
                                    emit(events_tx, TurnEvent::TextDelta(clean));
                                }
                            } else {
                                emit(events_tx, TurnEvent::TextDelta(t.clone()));
                            }
                        }
                        StreamEvent::Reasoning(r) => {
                            if !r.is_empty() {
                                first_decode_token_at.get_or_insert_with(Instant::now);
                            }
                            emit(events_tx, TurnEvent::ReasoningDelta(r.clone()));
                        }
                        StreamEvent::ToolCallDelta {
                            name,
                            arguments_delta,
                            ..
                        } => {
                            if name.is_some() {
                                emitted_visible_token = true;
                            }
                            if name.is_some()
                                || arguments_delta.as_ref().is_some_and(|s| !s.is_empty())
                            {
                                first_decode_token_at.get_or_insert_with(Instant::now);
                            }
                        }
                        _ => {}
                    },
                )
                .await;

                match res {
                    Ok(ok) => {
                        if let Some(filter) = dsml_filter.as_mut()
                            && let Some(tail) = filter.finish()
                        {
                            emit(events_tx, TurnEvent::TextDelta(tail));
                        }
                        let decode_elapsed = first_decode_token_at
                            .map(|t| t.elapsed())
                            .unwrap_or(Duration::ZERO);
                        *active_idx = idx;
                        return Ok((ok, decode_elapsed));
                    }
                    Err(err) => {
                        // Crucial invariant: NEVER retry or fall back once visible output has streamed.
                        if emitted_visible_token {
                            debug!(
                                "stream failed after emitting output; aborting without fallback"
                            );
                            return Err((err, true));
                        }
                        if matches!(err, LlmError::Cancelled) {
                            return Err((err, false));
                        }
                        if allow_overflow_return && is_context_overflow_error(&err) {
                            *active_idx = idx;
                            return Err((err, false));
                        }
                        if err.is_retryable() && attempt <= MAX_API_RETRIES {
                            let backoff_ms = 500u64.saturating_mul(1u64 << (attempt - 1).min(4));
                            let wait = err
                                .retry_after_duration()
                                .unwrap_or_else(|| Duration::from_millis(backoff_ms))
                                .min(Duration::from_secs(10));
                            if let Some(rx) = cancel_rx {
                                if *rx.borrow() {
                                    return Err((LlmError::Cancelled, false));
                                }
                                let mut cloned = rx.clone();
                                tokio::select! {
                                    biased;
                                    _ = cloned.wait_for(|v| *v) => return Err((LlmError::Cancelled, false)),
                                    _ = tokio::time::sleep(wait) => {}
                                }
                            } else {
                                tokio::time::sleep(wait).await;
                            }
                            continue;
                        }
                        if !err.is_fallback_eligible() {
                            return Err((err, false));
                        }
                        last_error = Some(err);
                        break;
                    }
                }
            }
        }

        Err((
            last_error
                .unwrap_or_else(|| LlmError::Generic("All configured services failed".to_string())),
            false,
        ))
    }
}

fn inject_steering_notes(
    options: &mut TurnOptions<'_>,
    working_history: &mut Vec<ChatMessage>,
    request_history: &mut Vec<ChatMessage>,
    events_tx: Option<&mpsc::UnboundedSender<TurnEvent>>,
) -> usize {
    let mut notes = Vec::new();
    if let Some(rx) = options.steering_rx.as_deref_mut() {
        while let Ok(note) = rx.try_recv() {
            if !note.trim().is_empty() {
                notes.push(note);
            }
        }
    }
    if let Some(queue) = options.steering_queue {
        for note in queue.drain() {
            if !note.trim().is_empty() {
                notes.push(note);
            }
        }
    }
    if notes.is_empty() {
        return 0;
    }

    emit(
        events_tx,
        TurnEvent::Status("Applying steering note...".to_string()),
    );
    let count = notes.len();
    for note in notes {
        let steer_msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(note)],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };
        working_history.push(steer_msg.clone());
        request_history.push(steer_msg.clone());
        emit(events_tx, TurnEvent::MessageAppended(Box::new(steer_msg)));
    }
    count
}

#[allow(clippy::too_many_arguments)]
fn emit_turn_telemetry(
    events_tx: Option<&mpsc::UnboundedSender<TurnEvent>>,
    active: &ProviderCandidate,
    input_tokens: i64,
    output_tokens: i64,
    cache_hit_tokens: i64,
    cache_miss_tokens: i64,
    context_tokens_used: i64,
    timings_predicted_tokens: f64,
    timings_predicted_ms: f64,
    reported_tok_per_sec: Option<f64>,
    decode_ms: f64,
    elapsed: Duration,
) -> TurnStats {
    let elapsed_ms = elapsed.as_millis() as i64;
    let decode_elapsed_ms = if timings_predicted_ms > 0.0 {
        timings_predicted_ms.round() as i64
    } else {
        decode_ms.round() as i64
    };
    let tok_per_sec = compute_weighted_tok_per_sec(
        timings_predicted_tokens,
        timings_predicted_ms,
        reported_tok_per_sec,
        output_tokens,
        decode_ms,
    );
    let estimated_cost_usd = estimate_cost_usd(
        active.service.id,
        &active.credentials.model_id,
        input_tokens,
        output_tokens,
        cache_hit_tokens,
    );
    emit(
        events_tx,
        TurnEvent::Telemetry {
            input_tokens,
            output_tokens,
            cache_hit_tokens,
            tok_per_sec,
            elapsed_ms,
            estimated_cost_usd,
        },
    );
    TurnStats {
        input_tokens,
        output_tokens,
        cache_hit_tokens,
        cache_miss_tokens,
        context_tokens_used,
        tok_per_sec,
        decode_elapsed_ms,
        total_elapsed_ms: elapsed_ms,
        estimated_cost_usd,
    }
}

fn emit(tx: Option<&mpsc::UnboundedSender<TurnEvent>>, ev: TurnEvent) {
    if let Some(sender) = tx {
        let _ = sender.send(ev);
    }
}

fn last_assistant_response_id(messages: &[ChatMessage]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|m| m.role == ChatRole::Assistant)
        .and_then(|m| m.responses_id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::service_by_id;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn context_overflow_error_detection_matches_local_and_remote_providers() {
        assert!(is_context_overflow_error(&LlmError::BadRequest {
            status: 400,
            message: r#"{"error":{"type":"exceed_context_size_error","message":"request (34411 tokens) exceeds the available context size (32768 tokens)"}}"#.into(),
        }));
        assert!(is_context_overflow_error(&LlmError::BadRequest {
            status: 400,
            message:
                "This model's maximum context length is 32768 tokens (context_length_exceeded)"
                    .into(),
        }));
        assert!(is_context_overflow_error(&LlmError::BadRequest {
            status: 400,
            message: "prompt is too long: 210000 tokens > 200000 maximum".into(),
        }));
        assert!(!is_context_overflow_error(&LlmError::BadRequest {
            status: 400,
            message: "invalid JSON in request body".into(),
        }));
        assert!(!is_context_overflow_error(&LlmError::InvalidApiKey(
            "bad key".into()
        )));
        assert!(!is_context_overflow_error(&LlmError::RateLimited(
            "429".into()
        )));
    }

    #[tokio::test]
    async fn engine_compacts_and_retries_cleanly_on_context_overflow() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(StdMutex::new(Vec::<String>::new()));
        let captured_srv = captured.clone();

        let overflow_body = r#"{"error":{"type":"exceed_context_size_error","message":"request (34411 tokens) exceeds the available context size (32768 tokens)"}}"#;
        let round1 = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            overflow_body.len(),
            overflow_body
        );
        let round2 = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Here are 3 hikes near Toronto.\"}}]}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();

        tokio::spawn(async move {
            for resp in [round1, round2] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 262_144];
                let mut read_total = 0usize;
                loop {
                    let n = stream.read(&mut buf[read_total..]).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    read_total += n;
                    let text = String::from_utf8_lossy(&buf[..read_total]);
                    if let Some(hdr_end) = text.find("\r\n\r\n") {
                        let headers = &text[..hdr_end];
                        let content_len = headers
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if read_total >= hdr_end + 4 + content_len {
                            break;
                        }
                    }
                    if read_total >= buf.len() {
                        break;
                    }
                }
                captured_srv
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..read_total]).to_string());
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        // Tool-heavy single-turn history (~12K tokens — below proactive 87% of 32K, so the mock
        // server triggers HTTP 400 exceed_context_size_error on request #1, proving recovery!).
        let mut history = vec![ChatMessage {
            id: "u0".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(
                "Help me pick a weekend hike near Toronto.".into(),
            )],
            attachments: vec![],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1_700_000_000_000,
            stat: None,
            created_files: vec![],
        }];
        for i in 0..4 {
            history.push(ChatMessage {
                id: format!("a{i}"),
                role: ChatRole::Assistant,
                parts: vec![
                    MessagePart::Reasoning(format!("Thinking {i}: {}", "ponder ".repeat(80))),
                    MessagePart::ToolCall {
                        id: format!("c{i}"),
                        name: "web_fetch".into(),
                        arguments: format!(r#"{{"url":"https://example.com/{i}"}}"#),
                        thought_signature: None,
                        responses_reasoning_items: None,
                    },
                ],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 1_700_000_000_001 + i as i64,
                stat: None,
                created_files: vec![],
            });
            history.push(ChatMessage {
                id: format!("t{i}"),
                role: ChatRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_call_id: Some(format!("c{i}")),
                    tool_name: Some("web_fetch".into()),
                    content: format!("HIKE_PAGE_{i}: {}", "trail description html ".repeat(260)),
                    duration_ms: Some(10),
                }],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 1_700_000_000_010 + i as i64,
                stat: None,
                created_files: vec![],
            });
        }

        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let result = engine
            .run_turn_with_options(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "local-test".into(),
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            api_key: "sk-local".into(),
                            base_url: format!("http://{addr}"),
                            model_id: "bonsai-27b".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history,
                    system_prompt: Some("You are Gestu.".into()),
                    request_timeout: None,
                    allow_tools: false,
                },
                None,
                Some(&ev_tx),
                None,
                TurnOptions {
                    context_window_override: Some(32_768),
                    ..Default::default()
                },
            )
            .await
            .expect("overflow recovery retry should succeed");

        assert_eq!(
            result.last().unwrap().text(),
            "Here are 3 hikes near Toronto."
        );
        let reqs = captured.lock().unwrap();
        assert_eq!(
            reqs.len(),
            2,
            "expected 1 overflow failure + 1 compacted retry"
        );
        assert!(
            reqs[1].len() < reqs[0].len(),
            "retried request ({} bytes) must be strictly smaller than initial ({} bytes)",
            reqs[1].len(),
            reqs[0].len()
        );

        let mut saw_recovery_status = false;
        while let Ok(ev) = ev_rx.try_recv() {
            if let TurnEvent::Status(s) = ev
                && s.contains("compacting and retrying")
            {
                saw_recovery_status = true;
            }
        }
        assert!(
            saw_recovery_status,
            "expected overflow recovery status event"
        );
    }

    #[test]
    fn parses_context_limit_and_detects_loopback_local_endpoints() {
        let llama_err = LlmError::BadRequest {
            status: 400,
            message: r#"{"error":{"code":400,"message":"request (8459 tokens) exceeds the available context size (8192 tokens)","n_ctx":8192}}"#.into(),
        };
        assert_eq!(parse_context_limit_from_error(&llama_err), Some(8192));

        let vllm_err = LlmError::BadRequest {
            status: 400,
            message: "This model's maximum context length is 16384 tokens.".into(),
        };
        assert_eq!(parse_context_limit_from_error(&vllm_err), Some(16384));

        let transient = LlmError::from_status_with_retry_after(529, "overloaded".into(), Some(4));
        assert!(transient.is_retryable());
        assert_eq!(
            transient.retry_after_duration(),
            Some(Duration::from_secs(4))
        );

        let compat = service_by_id("openai-compatible");
        assert!(crate::catalog::is_local_endpoint(
            &compat,
            &ServiceCredentials {
                base_url: "http://localhost:11434/v1".into(),
                ..Default::default()
            }
        ));
        assert!(crate::catalog::is_local_endpoint(
            &compat,
            &ServiceCredentials {
                base_url: "http://127.0.0.1:1234/v1".into(),
                ..Default::default()
            }
        ));
        assert!(!crate::catalog::is_local_endpoint(
            &compat,
            &ServiceCredentials {
                base_url: "https://api.example.com/v1".into(),
                ..Default::default()
            }
        ));
    }

    #[test]
    fn search_output_hash_ignores_volatile_mcp_search_ids_and_detects_research_tools() {
        let a = r#"{"success":true,"content":"{\"search_id\":\"search_aaa111\",\"results\":[{\"url\":\"https://example.com/ai\"}]}"}"#;
        let b = r#"{"success":true,"content":"{\"search_id\":\"search_bbb222\",\"results\":[{\"url\":\"https://example.com/ai\"}]}"}"#;
        assert_eq!(
            search_output_hash("mcp__web__search", a),
            search_output_hash("mcp__web__search", b)
        );
        assert!(is_research_tool("web_search"));
        assert!(is_research_tool("web_fetch"));
        assert!(is_research_tool("read_result"));
        assert!(is_research_tool("mcp__parallel__web_search"));
        assert!(!is_research_tool("write_file"));
        // Codebase navigation & inspection must NEVER trigger the web-research loop breaker.
        assert!(!is_research_tool("fs_list"));
        assert!(!is_research_tool("fs_search"));
        assert!(!is_research_tool("fs_read"));
        assert!(!is_research_tool("git_status"));
        assert!(!is_research_tool("git_diff"));
        assert!(!is_research_tool("find_tools"));
        // Shell, file, git, browser, and desktop tools must NEVER be deduplicated across turns so
        // verification loops (cargo test -> edit -> cargo test) always re-execute fresh.
        assert!(!should_dedupe_write_across_turn("execute_shell_command"));
        assert!(!should_dedupe_write_across_turn("apply_patch"));
        assert!(!should_dedupe_write_across_turn("fs_edit"));
        assert!(!should_dedupe_write_across_turn("browser_click"));
        assert!(should_dedupe_write_across_turn("send_email"));
        assert!(should_dedupe_write_across_turn("send_notification"));
        assert!(is_stateful_interactive_tool("browser_screenshot"));
        assert!(is_stateful_interactive_tool("browser_scroll"));
        assert!(is_stateful_interactive_tool("desktop_screenshot"));
        assert!(is_stateful_interactive_tool("bg_output"));
        assert!(!is_stateful_interactive_tool("fs_read"));
    }

    #[tokio::test]
    async fn repeated_browser_screenshots_succeed_past_old_limit_of_three() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct ChangingScreenshotExecutor {
            dir: std::path::PathBuf,
            calls: AtomicUsize,
            identical_frames: bool,
        }

        impl ToolExecutor for ChangingScreenshotExecutor {
            fn tool_schemas(&self) -> Vec<ToolSchema> {
                vec![ToolSchema {
                    name: "browser_screenshot".into(),
                    description: "screenshot".into(),
                    parameters: json!({"type":"object","properties":{}}),
                }]
            }
            fn is_write_tool(&self, _name: &str) -> bool {
                false
            }
            fn execute_tool<'a>(
                &'a self,
                call: &'a ToolCallRecord,
            ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                let path = self.dir.join(format!("frame_{n}.jpg"));
                let bytes = if self.identical_frames {
                    b"SAME_FRAME_BYTES".to_vec()
                } else {
                    format!("ANIMATION_FRAME_{n}").into_bytes()
                };
                std::fs::write(&path, bytes).unwrap();
                let content = json!({
                    "success": true,
                    "path": path.display().to_string(),
                    "_inline_image_path": path.display().to_string(),
                })
                .to_string();
                let id = call.id.clone();
                let name = call.name.clone();
                Box::pin(async move {
                    ToolExecutionOutput {
                        tool_call_id: id,
                        tool_name: name,
                        content,
                        succeeded: true,
                        duration_ms: 5,
                    }
                })
            }
        }

        for (identical_frames, desired_calls) in [(false, 15usize), (true, 6usize)] {
            let tmp_dir = std::env::temp_dir().join(format!(
                "gestu-shot-loop-test-{}-{}",
                identical_frames,
                Uuid::new_v4()
            ));
            std::fs::create_dir_all(&tmp_dir).unwrap();

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            tokio::spawn(async move {
                for step in 0..=desired_calls {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 65536];
                    let _ = sock.read(&mut buf).await;
                    let body = if step < desired_calls {
                        format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_{step}\",\"type\":\"function\",\"function\":{{\"name\":\"browser_screenshot\",\"arguments\":\"{{}}\"}}}}]}}}}]}}\n\ndata: {{\"choices\":[{{\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
                        )
                    } else {
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Dealer finished drawing; ready for next hand.\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });

            let exec = ChangingScreenshotExecutor {
                dir: tmp_dir.clone(),
                calls: AtomicUsize::new(0),
                identical_frames,
            };
            let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
            let res = engine
                .run_turn(
                    TurnParams {
                        candidates: vec![ProviderCandidate {
                            instance_id: "test-inst".into(),
                            service: service_by_id("openai-compatible"),
                            credentials: ServiceCredentials {
                                api_key: "sk-test".into(),
                                base_url: format!("http://{addr}"),
                                model_id: "test-vision".into(),
                                ..Default::default()
                            },
                            fallback_display_name: None,
                        }],
                        history: vec![ChatMessage {
                            id: "u1".into(),
                            role: ChatRole::User,
                            parts: vec![MessagePart::Text("Play next hand".into())],
                            attachments: vec![],
                            ui_submission: None,
                            pending: false,
                            fallback_service_name: None,
                            status_note: false,
                            responses_id: None,
                            timestamp_epoch_ms: 1,
                            stat: None,
                            created_files: vec![],
                        }],
                        system_prompt: Some("You are Gestu.".into()),
                        request_timeout: None,
                        allow_tools: true,
                    },
                    Some(&exec),
                    None,
                    None,
                )
                .await
                .expect("repeated browser_screenshot turn should succeed");

            assert_eq!(exec.calls.load(Ordering::SeqCst), desired_calls);
            assert_eq!(
                res.last().unwrap().text(),
                "Dealer finished drawing; ready for next hand."
            );
            assert!(!res.last().unwrap().status_note);
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
    }

    #[test]
    fn cache_aware_batch_screenshot_pruning_preserves_prefix_until_trigger_and_keeps_user_uploads()
    {
        let mk_shot = |id: &str, name: &str, status_note: bool| ChatMessage {
            id: id.into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(format!("msg {id}"))],
            attachments: vec![gestu_storage::models::Attachment {
                size_bytes: 100,
                data: "AAAA".into(),
                mime_type: "image/jpeg".into(),
                file_name: Some(name.into()),
                uri: None,
            }],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note,
            responses_id: Some(format!("resp_{id}")),
            timestamp_epoch_ms: 1,
            stat: None,
            created_files: vec![],
        };

        // 1 user upload + 3 inline browser screenshots (below remote trigger=4): NO pruning yet so
        // prompt prefix cache stays 100% warm!
        let mut hist = vec![
            mk_shot("user-photo", "user_upload.jpg", false),
            mk_shot("s1", "browser_screenshot.jpg", true),
            mk_shot("s2", "browser_screenshot.jpg", true),
            mk_shot("s3", "browser_screenshot.jpg", true),
        ];
        assert_eq!(
            prune_inline_screenshots_batch(
                &mut hist,
                INLINE_SCREENSHOT_BATCH_TRIGGER_REMOTE,
                INLINE_SCREENSHOT_KEEP_REMOTE,
            ),
            0
        );
        assert_eq!(hist[1].attachments.len(), 1);

        // 4th inline screenshot hits trigger -> prunes oldest 2 in ONE batch, keeping newest 2 AND
        // never touching the user's own uploaded image.
        hist.push(mk_shot("s4", "browser_screenshot.jpg", true));
        let pruned = prune_inline_screenshots_batch(
            &mut hist,
            INLINE_SCREENSHOT_BATCH_TRIGGER_REMOTE,
            INLINE_SCREENSHOT_KEEP_REMOTE,
        );
        assert_eq!(pruned, 2);
        assert_eq!(
            hist[0].attachments.len(),
            1,
            "user upload must never be pruned"
        );
        assert!(hist[1].attachments.is_empty());
        assert!(hist[2].attachments.is_empty());
        assert_eq!(hist[3].attachments.len(), 1);
        assert_eq!(hist[4].attachments.len(), 1);
        assert!(hist[1].responses_id.is_none());
    }

    #[test]
    fn intra_batch_dedup_exempts_control_tools_and_surface_key_groups_desktop_vs_browser() {
        // Repeated desktop/browser interactive actions in one batch must NEVER be coalesced.
        for tool in [
            "desktop_scroll",
            "desktop_press_keys",
            "desktop_click",
            "desktop_window",
            "desktop_launch_app",
            "desktop_screenshot",
            "browser_scroll",
            "browser_click",
            "browser_screenshot",
        ] {
            assert!(!should_dedupe_within_batch(tool, true, true), "{tool}");
            assert!(!should_dedupe_within_batch(tool, true, false), "{tool}");
        }
        // Ordinary write tools and unordered reads still deduplicate inside a batch.
        assert!(should_dedupe_within_batch("send_email", true, true));
        assert!(should_dedupe_within_batch("fs_write", false, true));
        assert!(should_dedupe_within_batch("fs_read", false, false));
        assert!(!should_dedupe_within_batch("fs_read", true, false));

        // Surface keys group all desktop_* tools together and all browser_* tools together.
        assert_eq!(screenshot_surface_key("desktop_screenshot"), "desktop");
        assert_eq!(screenshot_surface_key("desktop_click"), "desktop");
        assert_eq!(screenshot_surface_key("desktop_press_keys"), "desktop");
        assert_eq!(screenshot_surface_key("browser_screenshot"), "browser");
        assert_eq!(screenshot_surface_key("browser_click"), "browser");
    }

    #[tokio::test]
    async fn repeated_desktop_actions_in_one_batch_all_execute_and_cross_tool_frames_dedup() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct BatchDesktopExec {
            dir: std::path::PathBuf,
            scroll_calls: AtomicUsize,
            shot_calls: AtomicUsize,
            click_calls: AtomicUsize,
        }

        impl ToolExecutor for BatchDesktopExec {
            fn tool_schemas(&self) -> Vec<ToolSchema> {
                ["desktop_scroll", "desktop_screenshot", "desktop_click"]
                    .into_iter()
                    .map(|n| ToolSchema {
                        name: n.into(),
                        description: n.into(),
                        parameters: json!({"type":"object","properties":{}}),
                    })
                    .collect()
            }
            fn is_write_tool(&self, name: &str) -> bool {
                name != "desktop_screenshot"
            }
            fn execute_tool<'a>(
                &'a self,
                call: &'a ToolCallRecord,
            ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
                let id = call.id.clone();
                let name = call.name.clone();
                let content = match name.as_str() {
                    "desktop_scroll" => {
                        let n = self.scroll_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        json!({"success": true, "step": n}).to_string()
                    }
                    "desktop_screenshot" => {
                        let n = self.shot_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        let p = self.dir.join(format!("desktop_shot_{n}.jpg"));
                        std::fs::write(&p, b"IDENTICAL_DESKTOP_FRAME").unwrap();
                        json!({"success": true, "_inline_image_path": p.display().to_string()})
                            .to_string()
                    }
                    "desktop_click" => {
                        let n = self.click_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        let p = self.dir.join(format!("desktop_click_{n}.jpg"));
                        std::fs::write(&p, b"IDENTICAL_DESKTOP_FRAME").unwrap();
                        json!({"success": true, "_inline_image_path": p.display().to_string()})
                            .to_string()
                    }
                    _ => json!({"success": true}).to_string(),
                };
                Box::pin(async move {
                    ToolExecutionOutput {
                        tool_call_id: id,
                        tool_name: name,
                        content,
                        succeeded: true,
                        duration_ms: 1,
                    }
                })
            }
        }

        let tmp_dir = std::env::temp_dir().join(format!("gestu-batch-desktop-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_requests = Arc::new(StdMutex::new(Vec::<String>::new()));
        let reqs_srv = Arc::clone(&captured_requests);

        tokio::spawn(async move {
            let responses = [
                // Step 0: two identical desktop_scroll calls + one desktop_screenshot in one batch.
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                    "{\"index\":0,\"id\":\"s0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_scroll\",\"arguments\":\"{\\\"amount\\\":-3}\"}},",
                    "{\"index\":1,\"id\":\"s1\",\"type\":\"function\",\"function\":{\"name\":\"desktop_scroll\",\"arguments\":\"{\\\"amount\\\":-3}\"}},",
                    "{\"index\":2,\"id\":\"s2\",\"type\":\"function\",\"function\":{\"name\":\"desktop_screenshot\",\"arguments\":\"{}\"}}",
                    "]}}]}\n\n",
                    "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n"
                ),
                // Step 1: desktop_click(observe=true) returns the exact same desktop frame bytes.
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                    "{\"index\":0,\"id\":\"c0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_click\",\"arguments\":\"{\\\"x\\\":5,\\\"y\\\":5,\\\"observe\\\":true}\"}}",
                    "]}}]}\n\n",
                    "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n"
                ),
                // Step 2: finish.
                "data: {\"choices\":[{\"delta\":{\"content\":\"Scrolled twice and verified.\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            ];
            for body in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 65536];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                reqs_srv
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let exec = BatchDesktopExec {
            dir: tmp_dir.clone(),
            scroll_calls: AtomicUsize::new(0),
            shot_calls: AtomicUsize::new(0),
            click_calls: AtomicUsize::new(0),
        };
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let res = engine
            .run_turn(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "test-inst".into(),
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            api_key: "sk-test".into(),
                            base_url: format!("http://{addr}"),
                            model_id: "test-vision".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history: vec![ChatMessage {
                        id: "u1".into(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text("Scroll down twice".into())],
                        attachments: vec![],
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: false,
                        responses_id: None,
                        timestamp_epoch_ms: 1,
                        stat: None,
                        created_files: vec![],
                    }],
                    system_prompt: Some("You are Gestu.".into()),
                    request_timeout: None,
                    allow_tools: true,
                },
                Some(&exec),
                None,
                None,
            )
            .await
            .expect("batch desktop turn should succeed");

        assert_eq!(
            exec.scroll_calls.load(Ordering::SeqCst),
            2,
            "both identical desktop_scroll calls in one batch must execute"
        );
        assert_eq!(exec.shot_calls.load(Ordering::SeqCst), 1);
        assert_eq!(exec.click_calls.load(Ordering::SeqCst), 1);
        assert_eq!(res.last().unwrap().text(), "Scrolled twice and verified.");

        // On request #2 (after desktop_click emitted identical frame bytes to desktop_screenshot),
        // cross-tool surface dedup must omit the duplicate image and note it.
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(
            reqs[2].contains("desktop_click frame is pixel-identical"),
            "expected surface-keyed dedup across desktop_screenshot -> desktop_click, got: {}",
            reqs[2]
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn tool_iteration_ceiling_is_60_default_and_150_in_full_access() {
        assert_eq!(MAX_TOOL_ITERATIONS, 60);
        assert_eq!(FULL_ACCESS_MAX_TOOL_ITERATIONS, 150);
        assert_eq!(max_tool_iterations_for(false), 60);
        assert_eq!(max_tool_iterations_for(true), 150);
    }

    #[test]
    fn large_context_models_raise_screenshot_batch_trigger_to_14_keeping_6() {
        assert_eq!(inline_screenshot_window_for(true, 1_000_000), (3, 1));
        assert_eq!(inline_screenshot_window_for(false, 128_000), (4, 2));
        assert_eq!(inline_screenshot_window_for(false, 400_000), (4, 2));
        assert_eq!(inline_screenshot_window_for(false, 500_000), (14, 6));
        assert_eq!(inline_screenshot_window_for(false, 1_000_000), (14, 6));

        let mk_shot = |i: usize| ChatMessage {
            id: format!("s{i}"),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(format!("shot {i}"))],
            attachments: vec![gestu_storage::models::Attachment {
                size_bytes: 100,
                data: "AAAA".into(),
                mime_type: "image/jpeg".into(),
                file_name: Some("desktop_screenshot.jpg".into()),
                uri: None,
            }],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: true,
            responses_id: None,
            timestamp_epoch_ms: 1,
            stat: None,
            created_files: vec![],
        };

        let (trigger, keep) = inline_screenshot_window_for(false, 1_000_000);
        let mut hist: Vec<ChatMessage> = (0..13).map(mk_shot).collect();
        assert_eq!(prune_inline_screenshots_batch(&mut hist, trigger, keep), 0);
        hist.push(mk_shot(13));
        assert_eq!(prune_inline_screenshots_batch(&mut hist, trigger, keep), 8);
        let remaining_images = hist.iter().filter(|m| !m.attachments.is_empty()).count();
        assert_eq!(remaining_images, 6);
    }

    #[test]
    fn dynamic_gui_continuation_effort_steps_down_clean_desktop_steps_only() {
        // iter == 0 always keeps full planning effort.
        assert_eq!(
            dynamic_gui_continuation_effort(0, true, "meta", "muse-ember-1.1", ""),
            None
        );
        assert_eq!(
            dynamic_gui_continuation_effort(0, true, "deepseek", "deepseek-flash", ""),
            None
        );

        // Clean desktop continuation on Default or Medium steps down to minimal (Meta Muse) / low (DeepSeek).
        assert_eq!(
            dynamic_gui_continuation_effort(1, true, "meta", "muse-ember-1.1", ""),
            Some("minimal")
        );
        assert_eq!(
            dynamic_gui_continuation_effort(2, true, "openrouter", "meta/muse-spark-open", "medium"),
            Some("minimal")
        );
        assert_eq!(
            dynamic_gui_continuation_effort(1, true, "meta", "muse-wonder-1.0", "medium"),
            Some("minimal")
        );
        assert_eq!(
            dynamic_gui_continuation_effort(1, true, "deepseek", "deepseek-flash", ""),
            Some("low")
        );
        assert_eq!(
            dynamic_gui_continuation_effort(
                2,
                true,
                "fireworksai",
                "accounts/fireworks/models/deepseek-v4p1-flash-1017",
                "medium"
            ),
            Some("low")
        );

        // Respect explicit High / Max / Off / Low user overrides.
        assert_eq!(
            dynamic_gui_continuation_effort(1, true, "meta", "muse-ember-1.1", "high"),
            None
        );
        assert_eq!(
            dynamic_gui_continuation_effort(1, true, "deepseek", "deepseek-flash", "max"),
            None
        );

        // Errors, no_change, or UIPI blocks restore full effort for recovery.
        assert!(!tool_output_is_clean_desktop_progress(
            "desktop_act",
            false,
            r#"{"ok":false}"#
        ));
        assert!(!tool_output_is_clean_desktop_progress(
            "desktop_act",
            true,
            r#"{"ok":true,"no_change":true}"#
        ));
        assert!(!tool_output_is_clean_desktop_progress(
            "desktop_click",
            true,
            r#"{"status":"no_change"}"#
        ));
        assert!(!tool_output_is_clean_desktop_progress(
            "desktop_click",
            true,
            r#"{"uipi_blocked":true}"#
        ));
        assert!(!tool_output_is_clean_desktop_progress(
            "desktop_act",
            true,
            r#"{"success":true,"no_visible_change":true}"#
        ));
        assert!(!tool_output_is_clean_desktop_progress(
            "desktop_act",
            true,
            r#"{"success":true,"_harness_hint":"Target did not respond; re-observe before retrying."}"#
        ));
        assert_eq!(
            dynamic_gui_continuation_effort(
                1,
                tool_output_is_clean_desktop_progress(
                    "desktop_act",
                    true,
                    r#"{"success":true,"no_visible_change":true}"#,
                ),
                "meta",
                "muse-ember-1.1",
                "",
            ),
            None
        );
        assert_eq!(
            dynamic_gui_continuation_effort(
                1,
                tool_output_is_clean_desktop_progress(
                    "desktop_act",
                    true,
                    r#"{"success":true,"_harness_hint":"Break click loop."}"#,
                ),
                "deepseek",
                "deepseek-flash",
                "",
            ),
            None
        );
        assert!(tool_output_is_clean_desktop_progress(
            "desktop_observe",
            true,
            r#"{"ok":true,"frame_id":"f1"}"#
        ));
        assert!(!tool_output_is_clean_desktop_progress(
            "execute_shell_command",
            true,
            r#"{"ok":true}"#
        ));
    }

    #[tokio::test]
    async fn engine_steps_down_effort_on_clean_desktop_continuation_and_restores_on_no_change() {
        struct DesktopEffortExec;
        impl ToolExecutor for DesktopEffortExec {
            fn tool_schemas(&self) -> Vec<ToolSchema> {
                ["desktop_observe", "desktop_act"]
                    .into_iter()
                    .map(|n| ToolSchema {
                        name: n.into(),
                        description: n.into(),
                        parameters: json!({"type":"object","properties":{}}),
                    })
                    .collect()
            }
            fn is_write_tool(&self, name: &str) -> bool {
                name == "desktop_act"
            }
            fn execute_tool<'a>(
                &'a self,
                call: &'a ToolCallRecord,
            ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
                let id = call.id.clone();
                let name = call.name.clone();
                let content = if name == "desktop_observe" {
                    json!({"ok": true, "window_id": "w1"}).to_string()
                } else {
                    json!({"ok": true, "no_change": true}).to_string()
                };
                Box::pin(async move {
                    ToolExecutionOutput {
                        tool_call_id: id,
                        tool_name: name,
                        content,
                        succeeded: true,
                        duration_ms: 3,
                    }
                })
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(StdMutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);

        tokio::spawn(async move {
            let responses = [
                // Iter 0: model calls desktop_observe (succeeds cleanly)
                concat!(
                    "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"c0\",\"name\":\"desktop_observe\",\"arguments\":\"{}\"}}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_0\",\"status\":\"completed\",\"output\":[]}}\n\n",
                    "data: [DONE]\n\n"
                ),
                // Iter 1: model calls desktop_act (returns no_change: true -> recovery)
                concat!(
                    "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"desktop_act\",\"arguments\":\"{}\"}}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[]}}\n\n",
                    "data: [DONE]\n\n"
                ),
                // Iter 2: final reply after recovery
                concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Done\"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_2\",\"status\":\"completed\",\"output\":[]}}\n\n",
                    "data: [DONE]\n\n"
                ),
            ];
            for body in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 65536];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                captured_srv
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let mut meta = service_by_id("meta");
        meta.previous_response_id = false; // keep replay simple in mock test
        let res = engine
            .run_turn(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "meta-test".into(),
                        service: meta,
                        credentials: ServiceCredentials {
                            api_key: "sk-meta".into(),
                            base_url: format!("http://{addr}/v1"),
                            model_id: "muse-ember-1.1".into(),
                            thinking_effort: String::new(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history: vec![ChatMessage {
                        id: "u0".into(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text("Click Play".into())],
                        attachments: vec![],
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: false,
                        responses_id: None,
                        timestamp_epoch_ms: 1,
                        stat: None,
                        created_files: vec![],
                    }],
                    system_prompt: Some("You are Gestu.".into()),
                    request_timeout: None,
                    allow_tools: true,
                },
                Some(&DesktopEffortExec),
                None,
                None,
            )
            .await
            .expect("turn should complete");
        assert_eq!(res.last().unwrap().text(), "Done");

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        let parse_effort = |raw: &str| -> Option<String> {
            let body = raw.split("\r\n\r\n").nth(1)?;
            let v: Value = serde_json::from_str(body).ok()?;
            v.get("reasoning")
                .and_then(|r| r.get("effort"))
                .and_then(|e| e.as_str())
                .map(str::to_string)
        };
        // Iter 0: full default ("medium" on Meta Muse)
        assert_eq!(parse_effort(&reqs[0]).as_deref(), Some("medium"));
        // Iter 1 (after clean desktop_observe): stepped down to "minimal"
        assert_eq!(parse_effort(&reqs[1]).as_deref(), Some("minimal"));
        // Iter 2 (after no_change recovery): restored to "medium"
        assert_eq!(parse_effort(&reqs[2]).as_deref(), Some("medium"));
    }

    #[tokio::test]
    async fn engine_prunes_at_turn_boundary_and_long_turn_checkpoint_only_at_16_images() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct MarathonObserveExec {
            dir: std::path::PathBuf,
            calls: AtomicUsize,
        }

        impl ToolExecutor for MarathonObserveExec {
            fn tool_schemas(&self) -> Vec<ToolSchema> {
                vec![ToolSchema {
                    name: "desktop_observe".into(),
                    description: "observe".into(),
                    parameters: json!({"type":"object","properties":{}}),
                }]
            }
            fn is_write_tool(&self, _name: &str) -> bool {
                false
            }
            fn execute_tool<'a>(
                &'a self,
                call: &'a ToolCallRecord,
            ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                let path = self.dir.join(format!("obs_{n}.jpg"));
                // Unique bytes per frame so duplicate-frame dedup doesn't suppress images.
                std::fs::write(&path, format!("UNIQUE_DESKTOP_FRAME_{n:04}_DATA")).unwrap();
                let legend = (1..=28)
                    .map(|m| format!("[{m}] Button \"Control {n}-{m} Label\""))
                    .collect::<Vec<_>>()
                    .join("\n");
                let content = json!({
                    "success": true,
                    "window_id": format!("w{n}"),
                    "window_title": "Marathon App",
                    "frame_id": format!("f{n}"),
                    "mark_count": 28,
                    "marks_legend": legend,
                    "_inline_image_path": path.display().to_string(),
                })
                .to_string();
                let id = call.id.clone();
                let name = call.name.clone();
                Box::pin(async move {
                    ToolExecutionOutput {
                        tool_call_id: id,
                        tool_name: name,
                        content,
                        succeeded: true,
                        duration_ms: 2,
                    }
                })
            }
        }

        let tmp_dir = std::env::temp_dir().join(format!("gestu-checkpoint-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(StdMutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);

        let total_steps = 17usize;
        tokio::spawn(async move {
            for step in 0..=total_steps {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 16384];
                let mut expected_total = None;
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if expected_total.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr = String::from_utf8_lossy(&buf[..pos]);
                        let cl = hdr
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(pos + 4 + cl);
                    }
                    if expected_total.is_some_and(|tot| buf.len() >= tot) {
                        break;
                    }
                }
                captured_srv
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                let body = if step < total_steps {
                    format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_{step}\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_observe\",\"arguments\":\"{{\\\"step\\\":{step}}}\"}}}}]}}}}]}}\n\ndata: {{\"choices\":[{{\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
                    )
                } else {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Completed 17 observations.\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let exec = MarathonObserveExec {
            dir: tmp_dir.clone(),
            calls: AtomicUsize::new(0),
        };
        // Use a remote service (`openai` pointing at our mock HTTP server — not loopback-local
        // because `is_local_endpoint` only treats `is_on_device` or `openai-compatible` as local).
        let mut remote_svc = service_by_id("openai");
        remote_svc.protocol = crate::catalog::ApiProtocol::ChatCompletions;
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let res = engine
            .run_turn_with_options(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "remote-test".into(),
                        service: remote_svc.clone(),
                        credentials: ServiceCredentials {
                            api_key: "sk-test".into(),
                            base_url: format!("http://{addr}/v1"),
                            model_id: "gpt-4.1".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history: vec![ChatMessage {
                        id: "u0".into(),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text("Inspect 17 frames".into())],
                        attachments: vec![gestu_storage::models::Attachment {
                            size_bytes: 16,
                            data: "VVNFUl9VUMxPQUQ=".into(),
                            mime_type: "image/png".into(),
                            file_name: Some("user_pic.png".into()),
                            uri: None,
                        }],
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: false,
                        responses_id: None,
                        timestamp_epoch_ms: 1,
                        stat: None,
                        created_files: vec![],
                    }],
                    system_prompt: Some("You are Gestu.".into()),
                    request_timeout: None,
                    allow_tools: true,
                },
                Some(&exec),
                None,
                None,
                TurnOptions {
                    context_window_override: Some(1_000_000),
                    ..Default::default()
                },
            )
            .await
            .expect("17-step turn should succeed");

        assert_eq!(res.last().unwrap().text(), "Completed 17 observations.");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), total_steps + 1);

        // Count `"type":"image_url"` parts in each HTTP request body (1 user image + tool images):
        // Requests 0..=15 must NEVER prune mid-turn (1, 2, 3, ..., 16 images in wire payload!).
        // Request 16 (after 16th screenshot triggers checkpoint!) drops to 1 user + 4 tool = 5 images!
        // Request 17 (after 17th screenshot) grows cleanly to 1 user + 5 tool = 6 images (no re-prune!).
        let count_imgs = |raw: &str| raw.matches("\"type\":\"image_url\"").count();
        for iter in 0..=15 {
            assert_eq!(
                count_imgs(&reqs[iter]),
                1 + iter,
                "iter {iter} must NOT prune mid-turn before threshold 16"
            );
            assert!(
                !reqs[iter].contains(crate::compaction::STALE_SCREENSHOT_OMITTED_NOTE),
                "iter {iter} should not have omitted screenshot notes yet"
            );
        }
        assert_eq!(
            count_imgs(&reqs[16]),
            1 + 4,
            "iter 16 must checkpoint 16 tool images down to 4 (plus 1 untouched user upload)"
        );
        assert!(
            reqs[16].contains(crate::compaction::STALE_SCREENSHOT_OMITTED_NOTE),
            "iter 16 must include omitted screenshot note"
        );
        assert!(
            reqs[16].contains("\\\"pruned\\\":true"),
            "iter 16 must also compact older desktop_observe JSON payloads"
        );
        assert_eq!(
            count_imgs(&reqs[17]),
            1 + 5,
            "iter 17 must NOT re-prune on every iteration"
        );

        // Turn 2 boundary prune: starting a fresh turn with Turn 1's 17 large desktop_observe
        // payloads + a new user prompt must compact Turn 1 down to 2 recent payloads BEFORE iter 0!
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let captured_t2 = Arc::new(StdMutex::new(String::new()));
        let cap_t2_srv = Arc::clone(&captured_t2);
        tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 16384];
            let mut expected = None;
            loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if expected.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let hdr = String::from_utf8_lossy(&buf[..pos]);
                    let cl = hdr
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    expected = Some(pos + 4 + cl);
                }
                if expected.is_some_and(|tot| buf.len() >= tot) {
                    break;
                }
            }
            *cap_t2_srv.lock().unwrap() = String::from_utf8_lossy(&buf).into_owned();
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"Turn 2 done.\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let mut turn2_history = res;
        turn2_history.push(ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Summarize what you saw".into())],
            attachments: vec![],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 2,
            stat: None,
            created_files: vec![],
        });
        let res2 = engine
            .run_turn_with_options(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "remote-test".into(),
                        service: remote_svc,
                        credentials: ServiceCredentials {
                            api_key: "sk-test".into(),
                            base_url: format!("http://{addr2}/v1"),
                            model_id: "gpt-4.1".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history: turn2_history,
                    system_prompt: Some("You are Gestu.".into()),
                    request_timeout: None,
                    allow_tools: false,
                },
                None,
                None,
                None,
                TurnOptions {
                    context_window_override: Some(1_000_000),
                    ..Default::default()
                },
            )
            .await
            .expect("turn 2 should succeed");
        assert_eq!(res2.last().unwrap().text(), "Turn 2 done.");
        let t2_req = captured_t2.lock().unwrap();
        // 15 of the 17 Turn-1 desktop_observe payloads pruned at turn boundary; 2 kept verbatim;
        // user upload on u0 still present!
        assert_eq!(t2_req.matches("\\\"pruned\\\":true").count(), 15);
        assert_eq!(t2_req.matches("\\\"marks_legend\\\":").count(), 2);
        assert_eq!(count_imgs(&t2_req), 1, "user upload on u0 must remain intact");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
