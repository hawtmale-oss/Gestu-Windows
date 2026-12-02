use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::adapters::StreamRequest;
use crate::messages::{
    MAX_REQUEST_MESSAGE_CHARS, build_anthropic_messages, cap_for_request, with_current_time,
};
use crate::sse::{SseOrBody, read_response_sse};
use crate::stream::{
    LlmError, StreamAccumulator, StreamEvent, StreamingChatResponse, ThinkingDepth,
};

#[derive(Debug, Deserialize)]
struct AnthropicChunkDto {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    delta: Option<AnthropicDelta>,
    #[serde(default)]
    content_block: Option<AnthropicContentBlock>,
    #[serde(default)]
    message: Option<AnthropicMessageMeta>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
    #[serde(default)]
    error: Option<AnthropicErrorBody>,
}

#[derive(Debug, Deserialize)]
struct AnthropicDelta {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicContentBlock {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicMessageMeta {
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Debug, Deserialize)]
struct AnthropicUsage {
    #[serde(default)]
    input_tokens: Option<i64>,
    #[serde(default)]
    output_tokens: Option<i64>,
    #[serde(default)]
    cache_read_input_tokens: Option<i64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct AnthropicErrorBody {
    #[serde(default)]
    message: Option<String>,
}

pub async fn stream_anthropic<F>(
    client: &Client,
    req: StreamRequest<'_>,
    mut on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    let key = req.credentials.api_key.trim();
    if key.is_empty() {
        return Err(LlmError::InvalidApiKey(
            "Anthropic API key is missing".to_string(),
        ));
    }
    let model_id = if req.credentials.model_id.trim().is_empty() {
        req.service.default_model.unwrap_or("claude-opus-5-5")
    } else {
        req.credentials.model_id.trim()
    };

    let thinking = ThinkingDepth::from_wire(&req.credentials.thinking_effort);
    let budget = thinking.anthropic_budget_tokens();
    let max_tokens = match budget {
        Some(b) if b >= 8192 => b + 8192,
        _ => 8192,
    };

    let prepped = with_current_time(&cap_for_request(req.messages, MAX_REQUEST_MESSAGE_CHARS), None);
    let wire_messages = build_anthropic_messages(&prepped);

    let mut body = json!({
        "model": model_id,
        "messages": wire_messages,
        "max_tokens": max_tokens,
        "stream": true,
    });

    if let Some(sys) = req.system_prompt
        && !sys.trim().is_empty()
    {
        body["system"] = json!([{
            "type": "text",
            "text": sys,
            "cache_control": { "type": "ephemeral" }
        }]);
    }

    if !req.tools.is_empty() {
        let last_idx = req.tools.len() - 1;
        let tools_json: Vec<Value> = req
            .tools
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut obj = json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                });
                if i == last_idx {
                    obj["cache_control"] = json!({ "type": "ephemeral" });
                }
                obj
            })
            .collect();
        body["tools"] = Value::Array(tools_json);
    }

    if let Some(b) = budget {
        body["thinking"] = json!({ "type": "enabled", "budget_tokens": b });
    }

    let url = if req.credentials.base_url.trim().is_empty() {
        req.service.chat_url.to_string()
    } else {
        format!(
            "{}/messages",
            req.credentials.base_url.trim().trim_end_matches('/')
        )
    };

    let http_req = client
        .post(&url)
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .json(&body);


    let first_byte_timeout = crate::adapters::effective_first_byte_timeout(
        req.service.is_on_device,
        req.request_timeout,
    );
    let resp = crate::adapters::send_with_first_byte_timeout(http_req, Some(first_byte_timeout)).await?;
    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let err_body = resp.text().await.unwrap_or_default();
        return Err(LlmError::from_status(code, err_body));
    }

    let mut accumulator = StreamAccumulator::new();
    let sse_outcome = read_response_sse(resp, |ev| {
        if ev.data.trim().is_empty() {
            return Ok(());
        }
        let chunk = match serde_json::from_str::<AnthropicChunkDto>(&ev.data) {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "dropped malformed anthropic SSE chunk");
                return Ok(());
            }
        };
        if chunk.r#type.as_deref() == Some("error") {
            let msg = chunk
                .error
                .and_then(|e| e.message)
                .unwrap_or_else(|| "Anthropic stream error".to_string());
            return Err(LlmError::Generic(format!("Anthropic: {msg}")));
        }
        for stream_ev in chunk_to_events(chunk) {
            accumulator.apply(&stream_ev);
            on_event(stream_ev);
        }
        Ok(())
    })
    .await?;

    match sse_outcome {
        SseOrBody::Streamed => Ok(accumulator.finish(true, None, None)),
        SseOrBody::WholeBody(raw) => {
            let val: Value = serde_json::from_str(&raw)
                .map_err(|e| LlmError::Generic(format!("Invalid Anthropic response: {e}")))?;
            let text = val
                .get("content")
                .and_then(|c| c.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            if p.get("type").and_then(|v| v.as_str()) == Some("text") {
                                p.get("text").and_then(|v| v.as_str())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            Ok(StreamingChatResponse {
                text,
                reasoning: None,
                tool_calls: Vec::new(),
                usage: Default::default(),
                streamed: false,
                responses_id: None,
                updated_quota: None,
                timings: None,
            })
        }
    }
}

fn chunk_to_events(chunk: AnthropicChunkDto) -> Vec<StreamEvent> {
    let mut out = Vec::new();
    match chunk.r#type.as_deref() {
        Some("message_start") => {
            if let Some(u) = chunk.message.and_then(|m| m.usage) {
                out.push(StreamEvent::Usage {
                    input_tokens: u.input_tokens,
                    output_tokens: u.output_tokens,
                    cache_hit_tokens: u.cache_read_input_tokens,
                    cache_miss_tokens: u.cache_creation_input_tokens,
                });
            }
        }
        Some("content_block_start") => {
            if let Some(block) = chunk.content_block
                && block.r#type.as_deref() == Some("tool_use")
            {
                out.push(StreamEvent::ToolCallDelta {
                    index: chunk.index.unwrap_or(0),
                    id: block.id,
                    name: block.name,
                    arguments_delta: None,
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
            }
        }
        Some("content_block_delta") => {
            if let Some(d) = chunk.delta {
                match d.r#type.as_deref() {
                    Some("text_delta") => {
                        if let Some(t) = d.text.filter(|s| !s.is_empty()) {
                            out.push(StreamEvent::Text(t));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = d.thinking.filter(|s| !s.is_empty()) {
                            out.push(StreamEvent::Reasoning(t));
                        }
                    }
                    Some("input_json_delta") => {
                        out.push(StreamEvent::ToolCallDelta {
                            index: chunk.index.unwrap_or(0),
                            id: None,
                            name: None,
                            arguments_delta: d.partial_json,
                            thought_signature: None,
                            responses_reasoning_items: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        Some("message_delta") => {
            if let Some(u) = chunk.usage {
                out.push(StreamEvent::Usage {
                    input_tokens: u.input_tokens,
                    output_tokens: u.output_tokens,
                    cache_hit_tokens: None,
                    cache_miss_tokens: None,
                });
            }
        }
        _ => {}
    }
    out
}
