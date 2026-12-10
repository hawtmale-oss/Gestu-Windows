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
use crate::pricing::estimate_cost_usd;
use crate::pro::{FreeManagedCloudManager, ProManager};
use crate::stream::{
    LlmError, ServiceCredentials, StreamEvent, StreamingChatResponse, ToolSchema,
};

pub const MAX_TOOL_ITERATIONS: usize = 35;
pub const MAX_API_RETRIES: usize = 2;
pub const MAX_OVERFLOW_RECOVERY_RETRIES: usize = 2;
pub const MAX_REPEATED_TOOL_BATCHES: usize = 3;
pub const MAX_SAME_TOOL_STREAK: usize = 6;
pub const MAX_EMPTY_SEARCH_STREAK: usize = 4;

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

fn search_output_hash(tool_name: &str, content: &str) -> u64 {
    let mut h = DefaultHasher::new();
    tool_name.to_ascii_lowercase().hash(&mut h);
    content.trim().hash(&mut h);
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

pub trait ToolExecutor: Send + Sync {
    fn tool_schemas(&self) -> Vec<ToolSchema>;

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

/// Thread-safe mid-turn steering queue matching `SteeringQueue.kt`.
#[derive(Debug, Clone, Default)]
pub struct SteeringQueue {
    pending: Arc<StdMutex<VecDeque<String>>>,
}

impl SteeringQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, message: impl Into<String>) {
        let msg = message.into();
        if msg.trim().is_empty() {
            return;
        }
        self.pending
            .lock()
            .expect("steering queue lock")
            .push_back(msg);
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.lock().expect("steering queue lock").is_empty()
    }

    pub fn drain(&self) -> Vec<String> {
        let mut guard = self.pending.lock().expect("steering queue lock");
        guard.drain(..).collect()
    }

    pub fn clear(&self) {
        self.pending.lock().expect("steering queue lock").clear();
    }

    /// S9b: snapshot without draining (composer queue chips).
    pub fn snapshot(&self) -> Vec<String> {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// S9b: remove the queued message at `index` (0 = oldest).
    pub fn remove_at(&self, index: usize) -> Option<String> {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(index)
    }
}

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
    pub total_privacy: Option<bool>,
    pub dry_run: Option<bool>,
    pub steering_rx: Option<&'a mut mpsc::UnboundedReceiver<String>>,
    pub steering_queue: Option<&'a SteeringQueue>,
    pub context_window_override: Option<usize>,
}

#[derive(Clone)]
pub struct ChatTurnEngine {
    client: Client,
    pro: Option<Arc<ProManager>>,
    free_cloud: Option<Arc<FreeManagedCloudManager>>,
    local_llama: Option<Arc<LocalLlamaEngine>>,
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
            total_privacy: false,
            dry_run: false,
        }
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
        self.run_turn_with_options(params, executor, events_tx, cancel_rx, TurnOptions::default())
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
        let mut request_history = working_history.clone();

        let schemas = if params.allow_tools {
            executor.map(|e| e.tool_schemas()).unwrap_or_default()
        } else {
            Vec::new()
        };

        let effective_total_privacy = options.total_privacy.unwrap_or(self.total_privacy);
        let effective_dry_run = options.dry_run.unwrap_or(self.dry_run);

        // Never auto-fallback into local/on-device inference.
        let mut remote_candidates: Vec<ProviderCandidate> = if params.candidates.len() > 1 {
            let primary = &params.candidates[0];
            let mut filtered = vec![primary.clone()];
            for c in params.candidates.iter().skip(1) {
                if !c.service.is_on_device {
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
            remote_candidates.retain(|c| {
                is_candidate_allowed_in_total_privacy_with_local_llama(c, local_ref)
            });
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

        let mut executed_write_ledger: HashMap<String, String> = HashMap::new();
        let mut last_batch_sig = String::new();
        let mut repeated_batch_count = 0usize;
        let mut last_single_tool: Option<String> = None;
        let mut same_tool_streak = 0usize;
        let mut last_batch_progressed = true;
        let mut empty_search_streak = 0usize;
        let mut search_stop_injected = false;
        let mut seen_search_output_hashes: HashSet<u64> = HashSet::new();

        let mut active_candidate_idx = 0usize;

        let mut total_input_tokens = 0i64;
        let mut total_output_tokens = 0i64;
        let mut total_cache_hit_tokens = 0i64;
        let mut total_cache_miss_tokens = 0i64;
        let mut total_decode_ms = 0.0f64;
        let mut timings_predicted_tokens = 0.0f64;
        let mut timings_predicted_ms = 0.0f64;
        let mut last_reported_tok_per_sec: Option<f64> = None;

        let mut overflow_recovery_attempts = 0usize;

        for iteration in 0..MAX_TOOL_ITERATIONS {
            if cancel_rx.is_some_and(|c| *c.borrow()) {
                return Err(LlmError::Cancelled);
            }

            // Drain any queued steering notes at the top of each iteration.
            inject_steering_notes(
                &mut options,
                &mut working_history,
                &mut request_history,
                events_tx,
            );

            // Proactive context-window pruning & compaction before sending to the provider.
            let target_cand = &remote_candidates[active_candidate_idx];
            let local_ctx = self
                .local_llama
                .as_ref()
                .map(|l| {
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
            let threshold = PromptBudgetArbitrator::compaction_threshold_for(
                &target_cand.service,
                &target_cand.credentials,
            );
            let compaction = PromptBudgetArbitrator::compact_history_if_needed(
                &request_history,
                params.system_prompt.as_deref(),
                &schemas,
                ctx_window,
                threshold,
                target_cand.service.is_on_device,
            );
            if compaction.compacted {
                info!(
                    before = compaction.estimated_tokens_before,
                    after = compaction.estimated_tokens_after,
                    pruned_tools = compaction.pruned_tool_results,
                    dropped = compaction.dropped_messages,
                    "compacted conversation context"
                );
                emit(events_tx, TurnEvent::Status("Compacting context...".to_string()));
                request_history = compaction.messages;
            }
            let effective_system_prompt = compaction.system_prompt;

            let iter_start = Instant::now();
            let (resp, iter_decode_elapsed) = loop {
                let prev_response_id = last_assistant_response_id(&request_history);
                let allow_overflow_return =
                    overflow_recovery_attempts < MAX_OVERFLOW_RECOVERY_RETRIES;
                let stream_resp = self
                    .call_with_fallback(
                        &remote_candidates,
                        &mut active_candidate_idx,
                        &request_history,
                        effective_system_prompt.as_deref(),
                        &schemas,
                        prev_response_id.as_deref(),
                        params.request_timeout,
                        allow_overflow_return,
                        events_tx,
                        cancel_rx,
                    )
                    .await;

                match stream_resp {
                    Ok(r) => break r,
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
                        let active_ctx = options.context_window_override.unwrap_or_else(|| {
                            PromptBudgetArbitrator::resolve_context_window(
                                &active_cand.service,
                                &active_cand.credentials,
                                local_ctx,
                            )
                        });
                        let recovery = PromptBudgetArbitrator::compact_for_context_overflow(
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
                        request_history = recovery.messages;
                        for msg in &mut request_history {
                            msg.responses_id = None;
                        }
                        continue;
                    }
                    Err((e, _)) => {
                        if let LlmError::QuotaExceeded {
                            is_free_tier,
                            ref quota,
                            ref message,
                            ..
                        } = e
                        {
                            if is_free_tier
                                && let Some(free) = &self.free_cloud
                            {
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
            emit(events_tx, TurnEvent::MessageAppended(Box::new(assistant_msg)));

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

                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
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
                warn!("aborting tool loop: model continued searching after empty-search stop instruction");
                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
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

            // 1. Consecutive identical batch signature guard (max 3).
            let batch_sig = calls
                .iter()
                .map(|c| format!("{}:{}", c.name, c.arguments))
                .collect::<Vec<_>>()
                .join("|");
            if !batch_sig.is_empty() && batch_sig == last_batch_sig {
                repeated_batch_count += 1;
            } else {
                last_batch_sig = batch_sig;
                repeated_batch_count = 1;
            }

            if repeated_batch_count >= MAX_REPEATED_TOOL_BATCHES {
                warn!("aborting tool loop due to repeated identical tool batch");
                let stats = emit_turn_telemetry(
                    events_tx,
                    active,
                    total_input_tokens,
                    total_output_tokens,
                    total_cache_hit_tokens,
                    total_cache_miss_tokens,
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
                return self
                    .finish_loop_limit(
                        &calls,
                        "Repeated identical tool call batch 3 times; stop calling tools and summarize progress.",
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
                    timings_predicted_tokens,
                    timings_predicted_ms,
                    last_reported_tok_per_sec,
                    total_decode_ms,
                    turn_start.elapsed(),
                );
                return self
                    .finish_loop_limit(
                        &calls,
                        "Same tool called 6 times without progress; explain the blocker cleanly.",
                        &mut working_history,
                        active,
                        fallback_label,
                        stats,
                        events_tx,
                    )
                    .await;
            }

            // 3. Classify deduplication (cross-iteration write ledger + intra-batch dedup + dry-run).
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
                if let Some(&orig_idx) = batch_seen.get(&key) {
                    reuse_from_batch[idx] = Some(orig_idx);
                    continue;
                }
                batch_seen.insert(key, idx);
                exec_indices.push(idx);
            }

            let mut any_progressed = false;
            let all_calls_are_search = calls.iter().all(|c| is_search_or_list_tool(&c.name));

            // Intercept write tools in dry-run mode without side effects.
            for &idx in &dry_run_indices {
                let call = &calls[idx];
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
                emit(
                    events_tx,
                    TurnEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    },
                );
            }

            // Execute non-deduplicated calls in parallel.
            let futs = exec_indices.iter().map(|&idx| exec.execute_tool(&calls[idx]));
            let results = join_all(futs).await;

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
                if exec.is_write_tool(&output.tool_name) && output.succeeded {
                    let key = format!("{}\0{}", calls[idx].name, calls[idx].arguments);
                    executed_write_ledger.insert(key, output.content.clone());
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
                    .expect("every planned slot populated");
                let request_content = if active.service.is_on_device {
                    ToolResultPruner::cap_local_tool_result(&out.tool_name, &out.content, iteration)
                } else {
                    out.content.clone()
                };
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
                let mut request_tool_msg = tool_msg.clone();
                if active.service.is_on_device {
                    request_tool_msg.parts = vec![MessagePart::ToolResult {
                        tool_call_id: Some(out.tool_call_id),
                        tool_name: Some(out.tool_name),
                        content: request_content,
                        duration_ms: Some(out.duration_ms),
                    }];
                }
                working_history.push(tool_msg.clone());
                request_history.push(request_tool_msg);
                emit(events_tx, TurnEvent::MessageAppended(Box::new(tool_msg)));
            }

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
        }

        // Hit 35-iteration ceiling.
        let active = &remote_candidates[active_candidate_idx];
        let stop_msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::Assistant,
            parts: vec![MessagePart::Text(
                "Reached maximum tool-call iterations (35). Stopping here.".to_string(),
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
        working_history.push(stop_msg.clone());
        emit(events_tx, TurnEvent::MessageAppended(Box::new(stop_msg)));
        let stats = emit_turn_telemetry(
            events_tx,
            active,
            total_input_tokens,
            total_output_tokens,
            total_cache_hit_tokens,
            total_cache_miss_tokens,
            timings_predicted_tokens,
            timings_predicted_ms,
            last_reported_tok_per_sec,
            total_decode_ms,
            turn_start.elapsed(),
        );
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
                let req = StreamRequest {
                    service: &cand.service,
                    credentials: &cand.credentials,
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
                            emit(events_tx, TurnEvent::TextDelta(t.clone()));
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
                        let decode_elapsed = first_decode_token_at
                            .map(|t| t.elapsed())
                            .unwrap_or(Duration::ZERO);
                        *active_idx = idx;
                        return Ok((ok, decode_elapsed));
                    }
                    Err(err) => {
                        // Crucial invariant: NEVER retry or fall back once visible output has streamed.
                        if emitted_visible_token {
                            debug!("stream failed after emitting output; aborting without fallback");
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
                            tokio::time::sleep(Duration::from_millis(400 * attempt as u64)).await;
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
            message: "This model's maximum context length is 32768 tokens (context_length_exceeded)".into(),
        }));
        assert!(is_context_overflow_error(&LlmError::BadRequest {
            status: 400,
            message: "prompt is too long: 210000 tokens > 200000 maximum".into(),
        }));
        assert!(!is_context_overflow_error(&LlmError::BadRequest {
            status: 400,
            message: "invalid JSON in request body".into(),
        }));
        assert!(!is_context_overflow_error(&LlmError::InvalidApiKey("bad key".into())));
        assert!(!is_context_overflow_error(&LlmError::RateLimited("429".into())));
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

        assert_eq!(result.last().unwrap().text(), "Here are 3 hikes near Toronto.");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2, "expected 1 overflow failure + 1 compacted retry");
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
        assert!(saw_recovery_status, "expected overflow recovery status event");
    }
}
