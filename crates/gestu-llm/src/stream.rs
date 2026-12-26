use std::collections::BTreeMap;

use gestu_storage::models::ToolCallRecord;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::local_llama::LocalGenerationTimings;

pub const FREE_MONTHLY_OUTPUT_TOKENS: i64 = 1_500_000;
pub const FREE_MONTHLY_INPUT_TOKENS: i64 = 15_000_000;
pub const FREE_THINKING_INPUT_CAP_TOKENS: i64 = 1_500_000;
pub const FREE_THINKING_OUTPUT_CAP_TOKENS: i64 = 500_000;
pub const LITE_MONTHLY_OUTPUT_TOKENS: i64 = 750_000;
pub const LITE_MONTHLY_INPUT_TOKENS: i64 = 50_000_000;
pub const PRO_MONTHLY_OUTPUT_TOKENS: i64 = 1_500_000;
pub const PRO_MONTHLY_INPUT_TOKENS: i64 = 100_000_000;
pub const PRO_MONTHLY_INCLUDED_TOKENS: i64 = PRO_MONTHLY_OUTPUT_TOKENS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ThinkingDepth {
    #[default]
    Default,
    Low,
    Medium,
    High,
    Max,
    Off,
}

impl ThinkingDepth {
    pub fn wire_value(&self) -> &'static str {
        match self {
            Self::Default => "",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "xhigh",
            Self::Off => "none",
        }
    }

    pub fn from_wire(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "minimal" | "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            "xhigh" | "max" => Self::Max,
            "none" | "off" => Self::Off,
            _ => Self::Default,
        }
    }

    pub fn anthropic_budget_tokens(&self) -> Option<i64> {
        match self {
            Self::Low => Some(1024),
            Self::Medium => Some(4096),
            Self::High => Some(16384),
            Self::Max => Some(32768),
            Self::Default | Self::Off => None,
        }
    }

    pub fn gemini_budget_tokens(&self) -> Option<i64> {
        match self {
            Self::Low => Some(2048),
            Self::Medium => Some(8192),
            Self::High => Some(32768),
            Self::Max => Some(65536),
            Self::Default => None,
            Self::Off => Some(0),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaStatus {
    #[serde(default)]
    pub period_id: String,
    #[serde(default)]
    pub used_tokens: i64,
    #[serde(default = "default_pro_limit")]
    pub limit_tokens: i64,
    #[serde(default)]
    pub renews_at_epoch_ms: Option<i64>,
    #[serde(default)]
    pub quota_mode: String,
    #[serde(default)]
    pub quota_unit: String,
    #[serde(default)]
    pub input_tokens_used: i64,
    #[serde(default)]
    pub input_tokens_limit: i64,
    #[serde(default)]
    pub output_tokens_used: i64,
    #[serde(default)]
    pub output_tokens_limit: i64,
}

fn default_pro_limit() -> i64 {
    PRO_MONTHLY_INCLUDED_TOKENS
}

impl QuotaStatus {
    pub fn is_ppm(&self) -> bool {
        self.quota_mode.eq_ignore_ascii_case("ppm") || self.quota_unit.eq_ignore_ascii_case("ppm")
    }

    pub fn is_exhausted(&self) -> bool {
        if self.is_ppm() {
            return false;
        }
        self.limit_tokens > 0 && self.used_tokens >= self.limit_tokens
    }

    pub fn parse_headers<F>(header_fn: F, default_limit: i64) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let period_id = header_fn("X-Gestu-Quota-Period")
            .unwrap_or_default()
            .trim()
            .to_string();
        let used_tokens =
            header_fn("X-Gestu-Quota-Used").and_then(|s| s.trim().parse::<i64>().ok());
        let limit_tokens = header_fn("X-Gestu-Quota-Limit")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&v| v > 0);
        let renews_at = header_fn("X-Gestu-Quota-Renews-At")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&v| v > 0);
        let quota_mode = header_fn("X-Gestu-Quota-Mode")
            .unwrap_or_default()
            .trim()
            .to_string();
        let quota_unit = header_fn("X-Gestu-Quota-Unit")
            .unwrap_or_default()
            .trim()
            .to_string();
        let input_used = header_fn("X-Gestu-Quota-Input-Used")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .map(|v| v.max(0));
        let input_limit = header_fn("X-Gestu-Quota-Input-Limit")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&v| v > 0);
        let output_used = header_fn("X-Gestu-Quota-Output-Used")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .map(|v| v.max(0));
        let output_limit = header_fn("X-Gestu-Quota-Output-Limit")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&v| v > 0);

        if period_id.is_empty()
            && used_tokens.is_none()
            && limit_tokens.is_none()
            && renews_at.is_none()
            && input_used.is_none()
            && output_used.is_none()
        {
            return None;
        }

        Some(Self {
            period_id,
            used_tokens: used_tokens.unwrap_or(0).max(0),
            limit_tokens: limit_tokens.unwrap_or(default_limit),
            renews_at_epoch_ms: renews_at,
            quota_mode,
            quota_unit,
            input_tokens_used: input_used.unwrap_or(0),
            input_tokens_limit: input_limit.unwrap_or(0),
            output_tokens_used: output_used.unwrap_or(0),
            output_tokens_limit: output_limit.unwrap_or(0),
        })
    }
}

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("Invalid or missing API key: {0}")]
    InvalidApiKey(String),
    #[error("Rate limited by provider: {0}")]
    RateLimited(String),
    #[error("{message}")]
    QuotaExceeded {
        is_free_tier: bool,
        resets_at: Option<i64>,
        message: String,
        quota: Option<Box<QuotaStatus>>,
    },
    #[error("Total Privacy Mode blocked outbound request: {0}")]
    TotalPrivacyBlocked(String),
    #[error("{0}")]
    MemoryPressure(String),
    #[error("Bad request ({status}): {message}")]
    BadRequest { status: u16, message: String },
    #[error("Temporary server error ({status}): {message}")]
    TransientServer {
        status: u16,
        message: String,
        retry_after_secs: Option<u64>,
    },
    #[error("Connection failed: {0}")]
    Connection(String),
    #[error("Cancelled")]
    Cancelled,
    #[error("Provider error: {0}")]
    Generic(String),
}

impl LlmError {
    pub fn from_status(status: u16, body: String) -> Self {
        Self::from_status_with_retry_after(status, body, None)
    }

    pub fn from_status_with_retry_after(
        status: u16,
        body: String,
        retry_after_secs: Option<u64>,
    ) -> Self {
        if let Some(siwc_msg) = crate::subscription_auth::friendly_openai_siwc_error(status, &body)
        {
            return if status == 429 {
                Self::RateLimited(siwc_msg)
            } else {
                Self::Generic(siwc_msg)
            };
        }
        let lower = body.to_ascii_lowercase();
        if status == 401
            || status == 403
            || lower.contains("api_key_invalid")
            || lower.contains("invalid_api_key")
        {
            return Self::InvalidApiKey(if body.is_empty() {
                format!("HTTP {status}")
            } else {
                body
            });
        }
        if status == 429 {
            return Self::RateLimited(if body.is_empty() {
                "HTTP 429".to_string()
            } else {
                body
            });
        }
        if status == 400 || status == 404 || status == 422 {
            return Self::BadRequest {
                status,
                message: body,
            };
        }
        if matches!(status, 500 | 502 | 503 | 504 | 529) {
            return Self::TransientServer {
                status,
                message: if body.is_empty() {
                    format!("HTTP {status}")
                } else {
                    body
                },
                retry_after_secs,
            };
        }
        Self::Generic(format!("HTTP {status}: {body}"))
    }

    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::RateLimited(_) | Self::TransientServer { .. } | Self::Connection(_)
        )
    }

    pub fn retry_after_duration(&self) -> Option<std::time::Duration> {
        match self {
            Self::TransientServer {
                retry_after_secs: Some(s),
                ..
            } => Some(std::time::Duration::from_secs((*s).clamp(1, 15))),
            _ => None,
        }
    }

    pub fn is_fallback_eligible(&self) -> bool {
        !matches!(
            self,
            Self::Cancelled | Self::TotalPrivacyBlocked(_) | Self::MemoryPressure(_)
        )
    }

    /// Whether a stream failure before any visible output should fail fast instead of falling back
    /// to a non-streaming whole-body request on the same provider (matching Android
    /// `isNonFallbackStreamFailure`). Only HTTP 400 errors that explicitly mention streaming allow
    /// one non-streaming fallback; deterministic auth, quota, privacy, and non-stream 400 errors
    /// fail fast.
    pub fn is_non_fallback_stream_failure(&self) -> bool {
        match self {
            Self::BadRequest { message, .. } => {
                !message.to_ascii_lowercase().contains("stream")
            }
            Self::InvalidApiKey(_)
            | Self::QuotaExceeded { .. }
            | Self::TotalPrivacyBlocked(_)
            | Self::MemoryPressure(_)
            | Self::Cancelled => true,
            _ => false,
        }
    }

    pub fn rejected_previous_response_id(&self) -> bool {
        let Self::BadRequest { message, .. } = self else {
            return false;
        };
        let lower = message.to_ascii_lowercase();
        lower.contains("previous_response_id")
            || lower.contains("previous response")
            || (lower.contains("referenced response")
                && (lower.contains("not found") || lower.contains("expired")))
            || (lower.contains("reasoning_text") && lower.contains("passed back"))
            || (lower.contains("reasoning item") && lower.contains("not found"))
    }

    pub fn rejected_reasoning_summary(&self) -> bool {
        let Self::BadRequest { message, .. } = self else {
            return false;
        };
        let lower = message.to_ascii_lowercase();
        let mentions_reasoning = lower.contains("reasoning");
        if mentions_reasoning && lower.contains("summar") {
            return true;
        }
        let unsupported = [
            "unsupported",
            "not supported",
            "does not support",
            "unknown",
            "unrecognized",
            "invalid",
        ]
        .iter()
        .any(|kw| lower.contains(kw));
        mentions_reasoning && unsupported
    }
}

impl From<reqwest::Error> for LlmError {
    fn from(err: reqwest::Error) -> Self {
        Self::Connection(err.to_string())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Text(String),
    Reasoning(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: Option<String>,
        thought_signature: Option<String>,
        responses_reasoning_items: Option<Vec<serde_json::Map<String, Value>>>,
    },
    Usage {
        input_tokens: Option<i64>,
        output_tokens: Option<i64>,
        cache_hit_tokens: Option<i64>,
        cache_miss_tokens: Option<i64>,
    },
    Timings(LocalGenerationTimings),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_hit_tokens: Option<i64>,
    pub cache_miss_tokens: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct StreamingChatResponse {
    pub text: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCallRecord>,
    pub usage: TokenUsage,
    pub streamed: bool,
    pub responses_id: Option<String>,
    pub updated_quota: Option<QuotaStatus>,
    pub timings: Option<LocalGenerationTimings>,
}

#[derive(Debug, Default)]
struct MutableCall {
    id: String,
    name: String,
    arguments: String,
    thought_signature: Option<String>,
    responses_reasoning_items: Option<Vec<serde_json::Map<String, Value>>>,
}

/// Reassembles `StreamEvent` items into a complete turn payload matching `StreamAccumulator.kt`.
#[derive(Debug, Default)]
pub struct StreamAccumulator {
    text: String,
    reasoning: String,
    calls: BTreeMap<usize, MutableCall>,
    pub usage: TokenUsage,
    pub timings: Option<LocalGenerationTimings>,
}

impl StreamAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.reasoning.is_empty() && self.calls.is_empty()
    }

    pub fn has_visible_output(&self) -> bool {
        !self.text.is_empty() || !self.calls.is_empty()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn reasoning(&self) -> Option<&str> {
        if self.reasoning.is_empty() {
            None
        } else {
            Some(&self.reasoning)
        }
    }

    pub fn apply(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::Text(t) => self.text.push_str(t),
            StreamEvent::Reasoning(r) => self.reasoning.push_str(r),
            StreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
                thought_signature,
                responses_reasoning_items,
            } => {
                let entry = self.calls.entry(*index).or_default();
                if let Some(id_val) = id
                    && !id_val.is_empty()
                {
                    entry.id = id_val.clone();
                }
                if let Some(name_val) = name
                    && !name_val.is_empty()
                {
                    entry.name = name_val.clone();
                }
                if let Some(args) = arguments_delta {
                    entry.arguments.push_str(args);
                }
                if let Some(sig) = thought_signature
                    && !sig.is_empty()
                {
                    entry.thought_signature = Some(sig.clone());
                }
                if let Some(items) = responses_reasoning_items
                    && !items.is_empty()
                {
                    entry.responses_reasoning_items = Some(items.clone());
                }
            }
            StreamEvent::Usage {
                input_tokens,
                output_tokens,
                cache_hit_tokens,
                cache_miss_tokens,
            } => {
                if let Some(v) = input_tokens {
                    self.usage.input_tokens = Some(*v);
                }
                if let Some(v) = output_tokens {
                    self.usage.output_tokens = Some(*v);
                }
                if let Some(v) = cache_hit_tokens {
                    self.usage.cache_hit_tokens = Some(*v);
                }
                if let Some(v) = cache_miss_tokens {
                    self.usage.cache_miss_tokens = Some(*v);
                }
            }
            StreamEvent::Timings(t) => {
                if self.usage.input_tokens.is_none() {
                    self.usage.input_tokens = Some((t.prompt_tokens + t.cache_tokens) as i64);
                }
                if self.usage.output_tokens.is_none() {
                    self.usage.output_tokens = Some(t.generated_tokens as i64);
                }
                if self.usage.cache_hit_tokens.is_none() {
                    self.usage.cache_hit_tokens = Some(t.cache_tokens as i64);
                }
                if self.usage.cache_miss_tokens.is_none() {
                    self.usage.cache_miss_tokens = Some(t.prompt_tokens as i64);
                }
                self.timings = Some(t.clone());
            }
        }
    }

    pub fn finish(
        self,
        streamed: bool,
        responses_id: Option<String>,
        updated_quota: Option<QuotaStatus>,
    ) -> StreamingChatResponse {
        let tool_calls = self
            .calls
            .into_iter()
            .filter_map(|(idx, c)| {
                if c.name.is_empty() {
                    return None;
                }
                let id = if c.id.is_empty() {
                    format!("call_{idx}_{}", c.name)
                } else {
                    c.id
                };
                let arguments = if c.arguments.trim().is_empty() {
                    "{}".to_string()
                } else {
                    c.arguments
                };
                Some(ToolCallRecord {
                    id,
                    name: c.name,
                    arguments,
                    thought_signature: c.thought_signature,
                    responses_reasoning_items: c.responses_reasoning_items,
                })
            })
            .collect();

        StreamingChatResponse {
            text: self.text,
            reasoning: if self.reasoning.is_empty() {
                None
            } else {
                Some(self.reasoning)
            },
            tool_calls,
            usage: self.usage,
            streamed,
            responses_id,
            updated_quota,
            timings: self.timings,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Default)]
pub struct ServiceCredentials {
    pub api_key: String,
    pub model_id: String,
    pub base_url: String,
    pub thinking_effort: String,
    pub is_managed_route: bool,
    pub is_free_managed_route: bool,
}

const THINK_TAG_PAIRS: &[(&str, &str)] = &[
    ("<think>", "</think>"),
    ("<thought>", "</thought>"),
    ("[THINK]", "[/THINK]"),
    ("<|thought|>", "<|/thought|>"),
];

/// Streaming inline reasoning-tag extractor (`<think>`, `<thought>`, `[THINK]`, `<|thought|>`).
///
/// Separates inline chain-of-thought tags emitted by OpenRouter, Groq, Ollama, vLLM, and local
/// chat templates into [`StreamEvent::Reasoning`] while preserving fenced markdown code blocks
/// verbatim and holding only the minimal suffix needed to avoid leaking partial tag tokens.
#[derive(Debug, Default)]
pub struct ThinkTagExtractor {
    pending: String,
    active_close_tag: Option<&'static str>,
    in_code_fence: bool,
    strip_leading_newlines: bool,
}

impl ThinkTagExtractor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &str) -> Vec<StreamEvent> {
        if chunk.is_empty() {
            return Vec::new();
        }
        self.pending.push_str(chunk);
        self.drain(false)
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        self.drain(true)
    }

    fn drain(&mut self, eof: bool) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        loop {
            if let Some(close_tag) = self.active_close_tag {
                if let Some(pos) = self.pending.find(close_tag) {
                    if pos > 0 {
                        out.push(StreamEvent::Reasoning(self.pending[..pos].to_string()));
                    }
                    self.pending.drain(..pos + close_tag.len());
                    self.active_close_tag = None;
                    self.strip_leading_newlines = true;
                    continue;
                }
                if eof {
                    if !self.pending.is_empty() {
                        out.push(StreamEvent::Reasoning(std::mem::take(&mut self.pending)));
                    }
                    self.active_close_tag = None;
                    break;
                }
                let keep = partial_suffix_len(&self.pending, &[close_tag]);
                let emit_len = self.pending.len().saturating_sub(keep);
                if emit_len > 0 {
                    out.push(StreamEvent::Reasoning(self.pending[..emit_len].to_string()));
                    self.pending.drain(..emit_len);
                }
                break;
            } else {
                if self.strip_leading_newlines {
                    let trimmed_start = self
                        .pending
                        .bytes()
                        .take_while(|&b| b == b'\r' || b == b'\n')
                        .count();
                    if trimmed_start > 0 {
                        self.pending.drain(..trimmed_start);
                    }
                    if !self.pending.is_empty() {
                        self.strip_leading_newlines = false;
                    }
                }
                if self.pending.is_empty() {
                    break;
                }

                // Track ``` fenced code blocks outside reasoning so examples containing `<think>`
                // are not stripped.
                if let Some(fence_pos) = self.pending.find("```") {
                    let earliest_tag = if self.in_code_fence {
                        None
                    } else {
                        find_earliest_open_tag(&self.pending[..fence_pos])
                    };
                    if let Some((tag_pos, open_tag, close_tag)) = earliest_tag {
                        if tag_pos > 0 {
                            out.push(StreamEvent::Text(self.pending[..tag_pos].to_string()));
                        }
                        self.pending.drain(..tag_pos + open_tag.len());
                        self.active_close_tag = Some(close_tag);
                        continue;
                    }
                    let after_fence = fence_pos + 3;
                    out.push(StreamEvent::Text(self.pending[..after_fence].to_string()));
                    self.pending.drain(..after_fence);
                    self.in_code_fence = !self.in_code_fence;
                    continue;
                }

                if self.in_code_fence {
                    if eof {
                        out.push(StreamEvent::Text(std::mem::take(&mut self.pending)));
                        break;
                    }
                    let keep = partial_suffix_len(&self.pending, &["```"]);
                    let emit_len = self.pending.len().saturating_sub(keep);
                    if emit_len > 0 {
                        out.push(StreamEvent::Text(self.pending[..emit_len].to_string()));
                        self.pending.drain(..emit_len);
                    }
                    break;
                }

                if let Some((tag_pos, open_tag, close_tag)) = find_earliest_open_tag(&self.pending)
                {
                    if tag_pos > 0 {
                        out.push(StreamEvent::Text(self.pending[..tag_pos].to_string()));
                    }
                    self.pending.drain(..tag_pos + open_tag.len());
                    self.active_close_tag = Some(close_tag);
                    continue;
                }

                if eof {
                    if !self.pending.is_empty() {
                        out.push(StreamEvent::Text(std::mem::take(&mut self.pending)));
                    }
                    break;
                }

                let open_candidates = ["<think>", "<thought>", "[THINK]", "<|thought|>", "```"];
                let keep = partial_suffix_len(&self.pending, &open_candidates);
                let emit_len = self.pending.len().saturating_sub(keep);
                if emit_len > 0 {
                    out.push(StreamEvent::Text(self.pending[..emit_len].to_string()));
                    self.pending.drain(..emit_len);
                }
                break;
            }
        }
        out
    }
}

fn find_earliest_open_tag(haystack: &str) -> Option<(usize, &'static str, &'static str)> {
    let mut best: Option<(usize, &'static str, &'static str)> = None;
    for &(open, close) in THINK_TAG_PAIRS {
        if let Some(pos) = haystack.find(open)
            && best.is_none_or(|(bpos, _, _)| pos < bpos)
        {
            best = Some((pos, open, close));
        }
    }
    best
}

fn partial_suffix_len(haystack: &str, patterns: &[&str]) -> usize {
    let bytes = haystack.as_bytes();
    let mut best = 0usize;
    for pat in patterns {
        let p = pat.as_bytes();
        let max_len = (p.len().saturating_sub(1)).min(bytes.len());
        for len in (best + 1..=max_len).rev() {
            if bytes[bytes.len() - len..] == p[..len] {
                best = len;
                break;
            }
        }
    }
    best
}

#[cfg(test)]
mod think_tag_tests {
    use super::*;

    #[test]
    fn extracts_split_think_and_thought_tags_without_leaking() {
        let mut ex = ThinkTagExtractor::new();
        let mut text = String::new();
        let mut reasoning = String::new();
        for piece in [
            "<thi",
            "nk>step ",
            "1</th",
            "ink>\n\nHello ",
            "[THI",
            "NK]more[/THINK]\nworld!",
        ] {
            for ev in ex.push(piece) {
                match ev {
                    StreamEvent::Text(t) => text.push_str(&t),
                    StreamEvent::Reasoning(r) => reasoning.push_str(&r),
                    _ => {}
                }
            }
        }
        for ev in ex.finish() {
            match ev {
                StreamEvent::Text(t) => text.push_str(&t),
                StreamEvent::Reasoning(r) => reasoning.push_str(&r),
                _ => {}
            }
        }
        assert_eq!(reasoning, "step 1more");
        assert_eq!(text, "Hello world!");
    }

    #[test]
    fn preserves_think_tag_examples_inside_fenced_code_blocks() {
        let mut ex = ThinkTagExtractor::new();
        let mut text = String::new();
        let mut reasoning = String::new();
        let sample = "Example:\n```xml\n<think>keep me</think>\n```\nDone.";
        for ev in ex.push(sample).into_iter().chain(ex.finish()) {
            match ev {
                StreamEvent::Text(t) => text.push_str(&t),
                StreamEvent::Reasoning(r) => reasoning.push_str(&r),
                _ => {}
            }
        }
        assert!(reasoning.is_empty());
        assert_eq!(text, sample);
    }

    #[test]
    fn thinking_depth_parses_minimal_and_xhigh_wire_tokens() {
        assert_eq!(ThinkingDepth::from_wire("minimal"), ThinkingDepth::Low);
        assert_eq!(ThinkingDepth::from_wire("MINIMAL"), ThinkingDepth::Low);
        assert_eq!(ThinkingDepth::from_wire("low"), ThinkingDepth::Low);
        assert_eq!(ThinkingDepth::from_wire("medium"), ThinkingDepth::Medium);
        assert_eq!(ThinkingDepth::from_wire("high"), ThinkingDepth::High);
        assert_eq!(ThinkingDepth::from_wire("xhigh"), ThinkingDepth::Max);
        assert_eq!(ThinkingDepth::from_wire("max"), ThinkingDepth::Max);
        assert_eq!(ThinkingDepth::from_wire("none"), ThinkingDepth::Off);
        assert_eq!(ThinkingDepth::from_wire("off"), ThinkingDepth::Off);
        assert_eq!(ThinkingDepth::from_wire(""), ThinkingDepth::Default);
    }
}
