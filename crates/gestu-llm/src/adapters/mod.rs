pub mod anthropic;
pub mod chat_completions;
pub mod cli_agent;
pub mod gemini;
pub mod responses;

use std::time::Duration;

use gestu_storage::models::ChatMessage;
use reqwest::Client;
use tokio::sync::watch;

use crate::catalog::{ApiProtocol, ServiceDef, should_use_responses};
use crate::local_llama::{
    LlamaLaunchConfig, LocalLlamaEngine, stream_llama_chat_completions,
};
use crate::stream::{
    FREE_MONTHLY_OUTPUT_TOKENS, LlmError, PRO_MONTHLY_INCLUDED_TOKENS, QuotaStatus,
    ServiceCredentials, StreamEvent, StreamingChatResponse, ToolSchema,
};

pub struct StreamRequest<'a> {
    pub service: &'a ServiceDef,
    pub credentials: &'a ServiceCredentials,
    pub messages: &'a [ChatMessage],
    pub system_prompt: Option<&'a str>,
    pub tools: &'a [ToolSchema],
    pub previous_response_id: Option<&'a str>,
    pub request_timeout: Option<Duration>,
}

/// Default time-to-first-byte timeout for remote cloud providers (180s).
pub const DEFAULT_REMOTE_FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(180);

/// Minimum time-to-first-byte timeout for local/on-device models (300s) so long prompt prefill
/// or initial reasoning on large local weights never times out prematurely.
pub const DEFAULT_LOCAL_FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(300);

/// Maximum idle gap between consecutive SSE chunks before treating the stream as stalled (150s).
pub const DEFAULT_SSE_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(150);

/// Resolves the effective TTFB timeout: local models always get at least 300s, remote models
/// default to 180s (or the caller's explicit override).
pub fn effective_first_byte_timeout(is_on_device: bool, requested: Option<Duration>) -> Duration {
    if is_on_device {
        requested
            .map(|d| d.max(DEFAULT_LOCAL_FIRST_BYTE_TIMEOUT))
            .unwrap_or(DEFAULT_LOCAL_FIRST_BYTE_TIMEOUT)
    } else {
        requested.unwrap_or(DEFAULT_REMOTE_FIRST_BYTE_TIMEOUT)
    }
}

/// Parses an integer `Retry-After` HTTP header in seconds, clamped to 1..=15s.
pub fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())?
        .trim();
    let secs: u64 = raw.parse().ok()?;
    Some(secs.clamp(1, 15))
}

async fn wait_for_cancel(cancel_rx: Option<&watch::Receiver<bool>>) {
    match cancel_rx {
        Some(rx) => {
            if *rx.borrow() {
                return;
            }
            let mut cloned = rx.clone();
            let _ = cloned.wait_for(|v| *v).await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Sends a streaming request, bounding only the wait for the response to begin.
///
/// A whole-request timeout on a streaming body cuts a long answer off mid-sentence (a local
/// model thinking for minutes, a 5,000-word essay). The wait for the first response is bounded
/// here; a body that goes silent is caught by the per-chunk idle timeout inside the SSE reader.
pub async fn send_with_first_byte_timeout(
    req: reqwest::RequestBuilder,
    first_byte: Option<Duration>,
) -> Result<reqwest::Response, LlmError> {
    send_with_first_byte_timeout_cancellable(req, first_byte, None).await
}

/// Like [`send_with_first_byte_timeout`], aborting immediately when `cancel_rx` becomes `true`.
pub async fn send_with_first_byte_timeout_cancellable(
    req: reqwest::RequestBuilder,
    first_byte: Option<Duration>,
    cancel_rx: Option<&watch::Receiver<bool>>,
) -> Result<reqwest::Response, LlmError> {
    if cancel_rx.is_some_and(|c| *c.borrow()) {
        return Err(LlmError::Cancelled);
    }
    match first_byte {
        Some(t) => tokio::select! {
            biased;
            _ = wait_for_cancel(cancel_rx) => Err(LlmError::Cancelled),
            res = tokio::time::timeout(t, req.send()) => match res {
                Ok(res) => Ok(res?),
                Err(_) => Err(LlmError::Connection(format!(
                    "No response within {}s",
                    t.as_secs()
                ))),
            }
        },
        None => tokio::select! {
            biased;
            _ = wait_for_cancel(cancel_rx) => Err(LlmError::Cancelled),
            res = req.send() => Ok(res?),
        },
    }
}

pub async fn stream_chat<F>(
    client: &Client,
    req: StreamRequest<'_>,
    cancel_rx: Option<&watch::Receiver<bool>>,
    on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    stream_chat_with_local_llama(client, None, req, cancel_rx, on_event).await
}

pub async fn stream_chat_with_local_llama<F>(
    client: &Client,
    local_llama: Option<&LocalLlamaEngine>,
    req: StreamRequest<'_>,
    cancel_rx: Option<&watch::Receiver<bool>>,
    on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    if cancel_rx.is_some_and(|c| *c.borrow()) {
        return Err(LlmError::Cancelled);
    }

    match req.service.protocol {
        ApiProtocol::CliAgent => cli_agent::stream_cli_agent(req, cancel_rx, on_event).await,
        ApiProtocol::AnthropicMessages => {
            anthropic::stream_anthropic(client, req, cancel_rx, on_event).await
        }
        ApiProtocol::GeminiGenerateContent => {
            gemini::stream_gemini(client, req, cancel_rx, on_event).await
        }
        ApiProtocol::Responses | ApiProtocol::ChatCompletions => {
            if should_use_responses(req.service, req.credentials) {
                responses::stream_responses(client, req, cancel_rx, on_event).await
            } else {
                chat_completions::stream_chat_completions(client, req, cancel_rx, on_event).await
            }
        }
        ApiProtocol::OnDevice => {
            if let Some(engine) = local_llama {
                return engine.stream_chat(req, cancel_rx, on_event).await;
            }
            let base_url = req.credentials.base_url.trim();
            if !base_url.is_empty() {
                let api_key = (!req.credentials.api_key.trim().is_empty())
                    .then_some(req.credentials.api_key.trim());
                let cfg = LlamaLaunchConfig::default();
                return stream_llama_chat_completions(
                    client,
                    base_url,
                    api_key,
                    &cfg,
                    false,
                    cfg.context_tokens,
                    req.messages,
                    req.system_prompt,
                    req.tools,
                    crate::stream::ThinkingDepth::from_wire(&req.credentials.thinking_effort),
                    req.request_timeout,
                    cancel_rx,
                    on_event,
                )
                .await;
            }
            Err(LlmError::Generic(
                "Local GGUF inference requires a LocalLlamaEngine handle (ChatTurnEngine::with_local_llama) or an external llama-server base_url.".to_string(),
            ))
        }
    }
}

pub(crate) fn extract_quota_from_response(
    headers: &reqwest::header::HeaderMap,
    credentials: &ServiceCredentials,
) -> Option<QuotaStatus> {
    if !credentials.is_managed_route && !credentials.is_free_managed_route {
        return None;
    }
    let default_limit = if credentials.is_free_managed_route {
        FREE_MONTHLY_OUTPUT_TOKENS
    } else {
        PRO_MONTHLY_INCLUDED_TOKENS
    };
    QuotaStatus::parse_headers(
        |name| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        },
        default_limit,
    )
}
