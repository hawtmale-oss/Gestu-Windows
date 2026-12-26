use reqwest::Client;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tracing::warn;

use crate::adapters::{StreamRequest, parse_retry_after_secs};
use crate::messages::{
    AnthropicMessage, MAX_REQUEST_MESSAGE_CHARS, build_anthropic_messages, cap_for_request,
    with_current_time,
};
use crate::sse::{SseOrBody, read_response_sse_cancellable};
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
    signature: Option<String>,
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
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    data: Option<String>,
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
    cancel_rx: Option<&watch::Receiver<bool>>,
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
        Some(b) if b >= 8192 => b + 16384,
        _ => 16384,
    };

    let prepped = with_current_time(
        &cap_for_request(req.messages, MAX_REQUEST_MESSAGE_CHARS),
        None,
    );
    let mut wire_messages = build_anthropic_messages(&prepped);
    apply_anthropic_history_cache_breakpoint(&mut wire_messages);

    let mut body = json!({
        "model": model_id,
        "messages": wire_messages,
        "max_tokens": max_tokens,
        "stream": true,
    });

    if let Some(sys) = req.system_prompt
        && !sys.trim().is_empty()
    {
        body["system"] = split_anthropic_system_blocks(sys);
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

    let mut http_req = client
        .post(&url)
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01");
    let mut beta_flags: Vec<&'static str> = Vec::new();
    if budget.is_some() && !req.tools.is_empty() {
        beta_flags.push("interleaved-thinking-2025-05-14");
    }
    if is_claude_1m_beta_model(model_id) {
        beta_flags.push("context-1m-2025-08-07");
    }
    if !beta_flags.is_empty() {
        http_req = http_req.header("anthropic-beta", beta_flags.join(","));
    }
    let http_req = http_req.json(&body);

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
    if !status.is_success() {
        let code = status.as_u16();
        let err_body = resp.text().await.unwrap_or_default();
        return Err(LlmError::from_status_with_retry_after(
            code,
            err_body,
            retry_after,
        ));
    }

    let mut accumulator = StreamAccumulator::new();
    let mut thinking_state = AnthropicThinkingState::default();
    let sse_outcome = read_response_sse_cancellable(resp, cancel_rx, |ev| {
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
        for stream_ev in chunk_to_events(chunk, &mut thinking_state) {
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

#[derive(Debug, Default)]
struct AnthropicThinkingState {
    active_index: Option<usize>,
    active_thinking: String,
    active_signature: String,
    completed_blocks: Vec<Map<String, Value>>,
    attached_to_tool_call: bool,
}

impl AnthropicThinkingState {
    fn flush_active_thinking(&mut self) {
        if self.active_index.take().is_some() && !self.active_signature.is_empty() {
            let mut block = Map::new();
            block.insert("type".into(), Value::String("thinking".into()));
            block.insert(
                "thinking".into(),
                Value::String(std::mem::take(&mut self.active_thinking)),
            );
            block.insert(
                "signature".into(),
                Value::String(std::mem::take(&mut self.active_signature)),
            );
            self.completed_blocks.push(block);
        } else {
            self.active_thinking.clear();
            self.active_signature.clear();
        }
    }

    fn take_replay_blocks_for_first_tool(&mut self) -> Option<Vec<Map<String, Value>>> {
        self.flush_active_thinking();
        if self.attached_to_tool_call || self.completed_blocks.is_empty() {
            return None;
        }
        self.attached_to_tool_call = true;
        Some(self.completed_blocks.clone())
    }
}

fn is_claude_1m_beta_model(model_id: &str) -> bool {
    let m = model_id.trim().to_ascii_lowercase();
    let base = m.rsplit('/').next().unwrap_or(&m);
    base.starts_with("claude-sonnet-4")
        || base.starts_with("claude-opus-4-6")
        || base.starts_with("claude-opus-4.6")
        || base.starts_with("claude-opus-4-7")
        || base.starts_with("claude-opus-4.7")
        || base.starts_with("claude-sonnet-5")
        || base.starts_with("claude-opus-5")
        || base.starts_with("claude-fable")
}

/// Splits the system prompt into a cached invariant prefix block and an optional uncached volatile
/// tail block (heartbeat additions, memories, loaded tools, UI issues, pinned notes, workspace
/// instructions, skills) so routine mid-chat mutations never invalidate Anthropic's ephemeral prompt
/// cache on the large static prefix.
fn split_anthropic_system_blocks(sys: &str) -> Value {
    const VOLATILE_MARKERS: &[&str] = &[
        "\n## Heartbeat Additions",
        "\n## User Preferences",
        "\n## Your Memories",
        "\n## Learnings",
        "\n## Known Issues & Resolutions",
        "\n## Additional Stored Memories",
        "\n## Loaded Tools",
        "\n## UI Issues In Your Last Layout",
        "\n## Live Widget Report",
        "\n## Pinned Notes",
        "\n## Active Voice Conversation",
        "\n## Workspace Instructions",
        "\n## Available Skills",
    ];
    let split_at = VOLATILE_MARKERS.iter().filter_map(|m| sys.find(m)).min();
    if let Some(idx) = split_at
        && idx >= 256
    {
        let static_part = sys[..idx].trim_end();
        let dynamic_part = sys[idx..].trim_start();
        if !static_part.is_empty() && !dynamic_part.is_empty() {
            return json!([
                {
                    "type": "text",
                    "text": static_part,
                    "cache_control": { "type": "ephemeral" }
                },
                {
                    "type": "text",
                    "text": dynamic_part
                }
            ]);
        }
    }
    json!([{
        "type": "text",
        "text": sys,
        "cache_control": { "type": "ephemeral" }
    }])
}

/// Marks the tail user/tool-result turn with an ephemeral cache breakpoint so multi-turn
/// Anthropic caches the prior conversation prefix alongside the system prompt and tool schemas.
/// Skips message breakpoints when a request carries an ephemeral `STORY_CONTEXT_HEADING` block
/// so earlier story turns remain byte-identical for prompt caching.
fn apply_anthropic_history_cache_breakpoint(messages: &mut [AnthropicMessage]) {
    if messages.len() < 2 {
        return;
    }
    let contains_story_context = messages.iter().any(|m| match &m.content {
        Value::String(s) => s.contains(crate::compaction::STORY_CONTEXT_HEADING),
        Value::Array(blocks) => blocks.iter().any(|b| {
            b.get("text")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.contains(crate::compaction::STORY_CONTEXT_HEADING))
        }),
        _ => false,
    });
    if contains_story_context {
        return;
    }
    let Some(last) = messages.last_mut() else {
        return;
    };
    match &mut last.content {
        Value::String(text) if !text.is_empty() => {
            let owned = std::mem::take(text);
            last.content = json!([{
                "type": "text",
                "text": owned,
                "cache_control": { "type": "ephemeral" }
            }]);
        }
        Value::Array(blocks) => {
            if let Some(Value::Object(obj)) = blocks.iter_mut().rev().find(|b| {
                b.as_object().is_some_and(|o| {
                    !matches!(
                        o.get("type").and_then(|v| v.as_str()),
                        Some("thinking" | "redacted_thinking")
                    )
                })
            }) {
                obj.insert("cache_control".into(), json!({ "type": "ephemeral" }));
            }
        }
        _ => {}
    }
}

fn anthropic_usage_event(u: AnthropicUsage) -> StreamEvent {
    let has_any_input = u.input_tokens.is_some()
        || u.cache_read_input_tokens.is_some()
        || u.cache_creation_input_tokens.is_some();
    let uncached = u.input_tokens.unwrap_or(0).max(0);
    let cache_read = u.cache_read_input_tokens.unwrap_or(0).max(0);
    let cache_create = u.cache_creation_input_tokens.unwrap_or(0).max(0);
    // Anthropic reports `input_tokens` as uncached tokens only, whereas Gestu's pricing and
    // ResponseStat treat `input_tokens` as total prompt tokens (matching OpenAI/Gemini).
    let total_input = has_any_input.then_some(uncached + cache_read + cache_create);
    let cache_miss = has_any_input.then_some(uncached + cache_create);
    StreamEvent::Usage {
        input_tokens: total_input,
        output_tokens: u.output_tokens,
        cache_hit_tokens: u.cache_read_input_tokens,
        cache_miss_tokens: cache_miss,
    }
}

fn chunk_to_events(
    chunk: AnthropicChunkDto,
    thinking_state: &mut AnthropicThinkingState,
) -> Vec<StreamEvent> {
    let mut out = Vec::new();
    match chunk.r#type.as_deref() {
        Some("message_start") => {
            if let Some(u) = chunk.message.and_then(|m| m.usage) {
                out.push(anthropic_usage_event(u));
            }
        }
        Some("content_block_start") => {
            if let Some(block) = chunk.content_block {
                match block.r#type.as_deref() {
                    Some("thinking") => {
                        thinking_state.flush_active_thinking();
                        thinking_state.active_index = Some(chunk.index.unwrap_or(0));
                        if let Some(t) = block.thinking.filter(|s| !s.is_empty()) {
                            thinking_state.active_thinking.push_str(&t);
                            out.push(StreamEvent::Reasoning(t));
                        }
                        if let Some(sig) = block.signature.filter(|s| !s.is_empty()) {
                            thinking_state.active_signature.push_str(&sig);
                        }
                    }
                    Some("redacted_thinking") => {
                        thinking_state.flush_active_thinking();
                        if let Some(data) = block.data.filter(|s| !s.is_empty()) {
                            let mut map = Map::new();
                            map.insert("type".into(), Value::String("redacted_thinking".into()));
                            map.insert("data".into(), Value::String(data));
                            thinking_state.completed_blocks.push(map);
                        }
                    }
                    Some("tool_use") => {
                        let replay = thinking_state.take_replay_blocks_for_first_tool();
                        out.push(StreamEvent::ToolCallDelta {
                            index: chunk.index.unwrap_or(0),
                            id: block.id,
                            name: block.name,
                            arguments_delta: None,
                            thought_signature: None,
                            responses_reasoning_items: replay,
                        });
                    }
                    _ => {}
                }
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
                            if thinking_state.active_index.is_some() {
                                thinking_state.active_thinking.push_str(&t);
                            }
                            out.push(StreamEvent::Reasoning(t));
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(sig) = d.signature.filter(|s| !s.is_empty())
                            && thinking_state.active_index.is_some()
                        {
                            thinking_state.active_signature.push_str(&sig);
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
        Some("content_block_stop") => {
            if thinking_state.active_index == chunk.index {
                thinking_state.flush_active_thinking();
            }
        }
        Some("message_delta") => {
            if let Some(u) = chunk.usage {
                out.push(anthropic_usage_event(u));
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_storage::models::{ChatMessage, ChatRole, MessagePart};

    #[test]
    fn anthropic_captures_and_replays_signed_thinking_and_redacted_blocks() {
        let mut st = AnthropicThinkingState::default();
        let events_1 = chunk_to_events(
            serde_json::from_value(json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "thinking", "thinking": "" }
            }))
            .unwrap(),
            &mut st,
        );
        assert!(events_1.is_empty());

        let events_2 = chunk_to_events(
            serde_json::from_value(json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "thinking_delta", "thinking": "Plan step 1" }
            }))
            .unwrap(),
            &mut st,
        );
        assert_eq!(events_2, vec![StreamEvent::Reasoning("Plan step 1".into())]);

        let _ = chunk_to_events(
            serde_json::from_value(json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "signature_delta", "signature": "sig_abc123" }
            }))
            .unwrap(),
            &mut st,
        );
        let _ = chunk_to_events(
            serde_json::from_value(json!({
                "type": "content_block_stop",
                "index": 0
            }))
            .unwrap(),
            &mut st,
        );
        let _ = chunk_to_events(
            serde_json::from_value(json!({
                "type": "content_block_start",
                "index": 1,
                "content_block": { "type": "redacted_thinking", "data": "opaque_blob" }
            }))
            .unwrap(),
            &mut st,
        );
        let tool_events = chunk_to_events(
            serde_json::from_value(json!({
                "type": "content_block_start",
                "index": 2,
                "content_block": { "type": "tool_use", "id": "toolu_1", "name": "calculate" }
            }))
            .unwrap(),
            &mut st,
        );
        let Some(StreamEvent::ToolCallDelta {
            responses_reasoning_items: Some(items),
            ..
        }) = tool_events.first()
        else {
            panic!("expected thinking blocks attached to first tool call: {tool_events:?}");
        };
        assert_eq!(items.len(), 2);

        // Replay back through `build_anthropic_messages` and verify thinking precedes tool_use.
        let msg = ChatMessage {
            id: "a1".into(),
            role: ChatRole::Assistant,
            parts: vec![MessagePart::ToolCall {
                id: "toolu_1".into(),
                name: "calculate".into(),
                arguments: r#"{"expression":"2+2"}"#.into(),
                thought_signature: None,
                responses_reasoning_items: Some(items.clone()),
            }],
            attachments: vec![],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: vec![],
        };
        let wire = build_anthropic_messages(&[msg]);
        let assistant = wire.iter().find(|m| m.role == "assistant").unwrap();
        let blocks = assistant.content.as_array().unwrap();
        assert_eq!(blocks[0]["type"], "thinking");
        assert_eq!(blocks[0]["thinking"], "Plan step 1");
        assert_eq!(blocks[0]["signature"], "sig_abc123");
        assert_eq!(blocks[1]["type"], "redacted_thinking");
        assert_eq!(blocks[1]["data"], "opaque_blob");
        assert_eq!(blocks[2]["type"], "tool_use");
    }

    #[test]
    fn anthropic_usage_sums_cached_and_uncached_input_tokens() {
        let ev = anthropic_usage_event(AnthropicUsage {
            input_tokens: Some(120),
            output_tokens: Some(45),
            cache_read_input_tokens: Some(10_000),
            cache_creation_input_tokens: Some(500),
        });
        assert_eq!(
            ev,
            StreamEvent::Usage {
                input_tokens: Some(10_620),
                output_tokens: Some(45),
                cache_hit_tokens: Some(10_000),
                cache_miss_tokens: Some(620),
            }
        );
    }

    #[test]
    fn anthropic_history_cache_breakpoint_marks_last_message() {
        let mut msgs = vec![
            AnthropicMessage {
                role: "user".into(),
                content: Value::String("first".into()),
            },
            AnthropicMessage {
                role: "assistant".into(),
                content: Value::String("reply".into()),
            },
        ];
        apply_anthropic_history_cache_breakpoint(&mut msgs);
        let blocks = msgs[1].content.as_array().unwrap();
        assert_eq!(blocks[0]["cache_control"]["type"], "ephemeral");
    }
}
