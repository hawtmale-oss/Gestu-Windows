use gestu_storage::models::ToolCallRecord;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::warn;

use crate::adapters::{StreamRequest, extract_quota_from_response, parse_retry_after_secs};
use crate::catalog::{ReasoningEffortScale, accepts_thinking_disable_toggle, resolve_url};
use crate::messages::{
    MAX_REQUEST_MESSAGE_CHARS, build_openai_messages, cap_for_request, with_current_time,
};
use crate::sse::{SseOrBody, read_response_sse_cancellable};
use crate::stream::{
    LlmError, StreamAccumulator, StreamEvent, StreamingChatResponse, ThinkTagExtractor,
    ThinkingDepth, TokenUsage,
};

#[derive(Debug, Deserialize)]
struct ChatChunkDto {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    usage: Option<UsageDto>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: Option<ChunkDelta>,
}

#[derive(Debug, Deserialize)]
struct ChunkDelta {
    #[serde(default)]
    content: Option<Value>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ChunkToolCall>>,
}

#[derive(Debug, Deserialize)]
struct ChunkToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChunkFunctionCall>,
}

#[derive(Debug, Deserialize)]
struct ChunkFunctionCall {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UsageDto {
    #[serde(default)]
    prompt_tokens: Option<i64>,
    #[serde(default)]
    completion_tokens: Option<i64>,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<i64>,
    #[serde(default)]
    prompt_cache_miss_tokens: Option<i64>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Debug, Deserialize)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct WholeChatResponseDto {
    #[serde(default)]
    choices: Vec<WholeChoice>,
    #[serde(default)]
    usage: Option<UsageDto>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct WholeChoice {
    #[serde(default)]
    message: Option<WholeMessage>,
}

#[derive(Debug, Deserialize)]
struct WholeMessage {
    #[serde(default)]
    content: Option<Value>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<WholeToolCall>>,
}

#[derive(Debug, Deserialize)]
struct WholeToolCall {
    #[serde(default)]
    id: String,
    #[serde(default)]
    function: WholeFunctionCall,
}

#[derive(Debug, Default, Deserialize)]
struct WholeFunctionCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: String,
}

fn flexible_content_to_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(|t| t.as_str())
                    .or_else(|| item.as_str())
            })
            .collect::<Vec<_>>()
            .join(""),
        Some(other) => other.to_string(),
    }
}

pub async fn stream_chat_completions<F>(
    client: &Client,
    req: StreamRequest<'_>,
    cancel_rx: Option<&watch::Receiver<bool>>,
    mut on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    let key = req.credentials.api_key.trim();
    if req.service.requires_api_key && !req.service.supports_optional_api_key && key.is_empty() {
        return Err(LlmError::InvalidApiKey(format!(
            "Missing API key for {}",
            req.service.display_name
        )));
    }

    let model_id = if req.credentials.model_id.trim().is_empty() {
        req.service.default_model.unwrap_or("").to_string()
    } else {
        req.credentials.model_id.trim().to_string()
    };

    let thinking = ThinkingDepth::from_wire(&req.credentials.thinking_effort);
    let scale = ReasoningEffortScale::for_service_and_model(req.service.id, &model_id);
    let can_disable = accepts_thinking_disable_toggle(req.service.id, &model_id)
        || req.credentials.is_managed_route
        || req.credentials.is_free_managed_route;

    let prepped = with_current_time(
        &cap_for_request(req.messages, MAX_REQUEST_MESSAGE_CHARS),
        None,
    );
    let wire_messages = build_openai_messages(
        req.service,
        &prepped,
        req.system_prompt,
        &model_id,
        !req.tools.is_empty(),
        thinking,
    );

    let is_local = crate::catalog::is_local_endpoint(req.service, req.credentials);
    let mut body = json!({
        "messages": wire_messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if is_local {
        body["cache_prompt"] = Value::Bool(true);
    }
    if !model_id.is_empty() {
        body["model"] = Value::String(model_id.clone());
    }
    if !req.tools.is_empty() {
        let tools_json: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(tools_json);
    }

    let effort = match thinking {
        ThinkingDepth::Default | ThinkingDepth::Off => "",
        ThinkingDepth::Low => scale.low(),
        ThinkingDepth::Medium => scale.medium(),
        ThinkingDepth::High => scale.high(),
        ThinkingDepth::Max => scale.max().unwrap_or("high"),
    };
    if req.service.id == "openrouter" {
        match thinking {
            ThinkingDepth::Default => {}
            ThinkingDepth::Off => {
                body["reasoning"] = json!({ "enabled": false });
            }
            ThinkingDepth::Low
            | ThinkingDepth::Medium
            | ThinkingDepth::High
            | ThinkingDepth::Max => {
                if !effort.is_empty() {
                    body["reasoning"] = json!({ "effort": effort });
                }
            }
        }
    } else {
        if !effort.is_empty() && req.service.accepts_reasoning_effort {
            body["reasoning_effort"] = Value::String(effort.to_string());
        }
        if thinking == ThinkingDepth::Off && can_disable {
            body["thinking"] = json!({ "type": "disabled" });
        }
        if is_local && thinking == ThinkingDepth::Off {
            body["chat_template_kwargs"] = json!({ "enable_thinking": false });
        }
    }

    let url = resolve_url(req.service, req.credentials, req.service.chat_url);
    let mut http_req = client.post(&url).json(&body);
    if !key.is_empty() {
        http_req = http_req.bearer_auth(key);
    }

    let first_byte_timeout = crate::adapters::effective_first_byte_timeout(
        req.service.is_on_device,
        req.request_timeout,
    );
    let resp = crate::adapters::send_with_first_byte_timeout_cancellable(
        http_req,
        Some(first_byte_timeout),
        cancel_rx,
    )
    .await?;
    let status = resp.status();
    let retry_after = parse_retry_after_secs(resp.headers());
    let quota = extract_quota_from_response(resp.headers(), req.credentials);

    if !status.is_success() {
        let code = status.as_u16();
        let err_body = resp.text().await.unwrap_or_default();
        if (code == 429 || code == 402)
            && (req.credentials.is_managed_route || req.credentials.is_free_managed_route)
        {
            let is_free_tier = req.credentials.is_free_managed_route;
            let resets_at = quota.as_ref().and_then(|q| q.renews_at_epoch_ms);
            let extracted_msg = serde_json::from_str::<Value>(&err_body)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(|e| e.get("message").and_then(|m| m.as_str()))
                        .or_else(|| v.get("message").and_then(|m| m.as_str()))
                        .map(|s| s.trim().to_string())
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if is_free_tier {
                        "Gestu Cloud Free is temporarily at capacity. Try again shortly, or switch to a local model, your own API key, or Pro."
                            .to_string()
                    } else if req.credentials.model_id == crate::pro::ULTRA_MANAGED_MODEL_ALIAS {
                        "Your monthly Gestu Ultra frontier allowance has been reached.".to_string()
                    } else {
                        "Your monthly Gestu Pro cloud allowance has been reached.".to_string()
                    }
                });
            return Err(LlmError::QuotaExceeded {
                is_free_tier,
                resets_at,
                message: extracted_msg,
                quota: quota.map(Box::new),
            });
        }
        return Err(LlmError::from_status_with_retry_after(
            code,
            err_body,
            retry_after,
        ));
    }

    let mut accumulator = StreamAccumulator::new();
    let mut think_extractor = ThinkTagExtractor::new();
    let sse_outcome = read_response_sse_cancellable(resp, cancel_rx, |ev| {
        if ev.data.trim() == "[DONE]" {
            return Ok(());
        }
        match serde_json::from_str::<ChatChunkDto>(&ev.data) {
            Ok(chunk) => {
                if let Some(err_val) = chunk.error {
                    return Err(parse_inline_error_value(&err_val));
                }
                for stream_ev in chunk_to_events(chunk) {
                    if let StreamEvent::Text(raw_text) = stream_ev {
                        for split_ev in think_extractor.push(&raw_text) {
                            accumulator.apply(&split_ev);
                            on_event(split_ev);
                        }
                    } else {
                        accumulator.apply(&stream_ev);
                        on_event(stream_ev);
                    }
                }
            }
            Err(e) => {
                warn!(error = %e, "dropped malformed openai-chat SSE chunk");
            }
        }
        Ok(())
    })
    .await?;

    match sse_outcome {
        SseOrBody::Streamed => {
            for tail_ev in think_extractor.finish() {
                accumulator.apply(&tail_ev);
                on_event(tail_ev);
            }
            Ok(accumulator.finish(true, None, quota))
        }
        SseOrBody::WholeBody(raw) => {
            let whole: WholeChatResponseDto = serde_json::from_str(&raw)
                .map_err(|e| LlmError::Generic(format!("Invalid chat response JSON: {e}")))?;
            if let Some(err_val) = whole.error {
                return Err(parse_inline_error_value(&err_val));
            }
            let msg = whole.choices.into_iter().next().and_then(|c| c.message);
            let raw_text =
                flexible_content_to_string(msg.as_ref().and_then(|m| m.content.as_ref()));
            let mut reasoning_buf = msg
                .as_ref()
                .and_then(|m| {
                    m.reasoning_content
                        .clone()
                        .or_else(|| m.reasoning.clone())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_default();
            let mut text = String::new();
            let mut ex = ThinkTagExtractor::new();
            for ev in ex.push(&raw_text).into_iter().chain(ex.finish()) {
                match ev {
                    StreamEvent::Text(t) => text.push_str(&t),
                    StreamEvent::Reasoning(r) => reasoning_buf.push_str(&r),
                    _ => {}
                }
            }
            let reasoning = (!reasoning_buf.is_empty()).then_some(reasoning_buf);
            let tool_calls = msg
                .and_then(|m| m.tool_calls)
                .unwrap_or_default()
                .into_iter()
                .map(|c| ToolCallRecord {
                    id: c.id,
                    name: c.function.name,
                    arguments: c.function.arguments,
                    thought_signature: None,
                    responses_reasoning_items: None,
                })
                .collect();
            let usage = whole
                .usage
                .map(|u| {
                    let hit = u
                        .prompt_cache_hit_tokens
                        .or_else(|| u.prompt_tokens_details.and_then(|d| d.cached_tokens));
                    let miss = u
                        .prompt_cache_miss_tokens
                        .or_else(|| hit.and_then(|h| u.prompt_tokens.map(|tot| (tot - h).max(0))));
                    TokenUsage {
                        input_tokens: u.prompt_tokens,
                        output_tokens: u.completion_tokens,
                        cache_hit_tokens: hit,
                        cache_miss_tokens: miss,
                    }
                })
                .unwrap_or_default();
            Ok(StreamingChatResponse {
                text,
                reasoning,
                tool_calls,
                usage,
                streamed: false,
                responses_id: None,
                updated_quota: quota,
                timings: None,
            })
        }
    }
}

fn parse_inline_error_value(err_val: &Value) -> LlmError {
    let code = err_val
        .get("code")
        .and_then(|c| {
            c.as_u64()
                .or_else(|| c.as_str().and_then(|s| s.parse().ok()))
        })
        .and_then(|c| u16::try_from(c).ok());
    let msg = err_val
        .get("message")
        .and_then(|m| m.as_str())
        .map(ToString::to_string)
        .unwrap_or_else(|| err_val.to_string());
    if let Some(status) = code
        && status >= 400
    {
        return LlmError::from_status(status, msg);
    }
    LlmError::Generic(msg)
}

fn chunk_to_events(chunk: ChatChunkDto) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    if let Some(u) = chunk.usage {
        let hit = u
            .prompt_cache_hit_tokens
            .or_else(|| u.prompt_tokens_details.and_then(|d| d.cached_tokens));
        let miss = u
            .prompt_cache_miss_tokens
            .or_else(|| hit.and_then(|h| u.prompt_tokens.map(|tot| (tot - h).max(0))));
        events.push(StreamEvent::Usage {
            input_tokens: u.prompt_tokens,
            output_tokens: u.completion_tokens,
            cache_hit_tokens: hit,
            cache_miss_tokens: miss,
        });
    }
    if let Some(choice) = chunk.choices.into_iter().next()
        && let Some(delta) = choice.delta
    {
        if let Some(r) = delta
            .reasoning_content
            .or(delta.reasoning)
            .filter(|s| !s.is_empty())
        {
            events.push(StreamEvent::Reasoning(r));
        }
        let text = flexible_content_to_string(delta.content.as_ref());
        if !text.is_empty() {
            events.push(StreamEvent::Text(text));
        }
        if let Some(calls) = delta.tool_calls {
            for tc in calls {
                events.push(StreamEvent::ToolCallDelta {
                    index: tc.index,
                    id: tc.id,
                    name: tc.function.as_ref().and_then(|f| f.name.clone()),
                    arguments_delta: tc.function.and_then(|f| f.arguments),
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
            }
        }
    }
    events
}
