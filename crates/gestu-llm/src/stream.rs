use std::collections::BTreeMap;

use gestu_storage::models::ToolCallRecord;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::local_llama::LocalGenerationTimings;

pub const PRO_MONTHLY_INCLUDED_TOKENS: i64 = 15_000_000;
pub const FREE_MONTHLY_OUTPUT_TOKENS: i64 = 200_000;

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
        match value.trim() {
            "low" => Self::Low,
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
        let used_tokens = header_fn("X-Gestu-Quota-Used").and_then(|s| s.trim().parse::<i64>().ok());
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
    #[error("Bad request ({status}): {message}")]
    BadRequest { status: u16, message: String },
    #[error("Connection failed: {0}")]
    Connection(String),
    #[error("Cancelled")]
    Cancelled,
    #[error("Provider error: {0}")]
    Generic(String),
}

impl LlmError {
    pub fn from_status(status: u16, body: String) -> Self {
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
        Self::Generic(format!("HTTP {status}: {body}"))
    }

    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::RateLimited(_) | Self::Connection(_))
    }

    pub fn is_fallback_eligible(&self) -> bool {
        !matches!(self, Self::Cancelled | Self::TotalPrivacyBlocked(_))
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
