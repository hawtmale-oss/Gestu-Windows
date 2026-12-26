use std::collections::HashSet;

use gestu_storage::models::ChatMessage;
use reqwest::Client;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tracing::warn;

use crate::adapters::{StreamRequest, parse_retry_after_secs};
use crate::catalog::{ReasoningEffortScale, ReasoningRequestMode, ServiceDef, responses_endpoint};
use crate::messages::{
    MAX_REQUEST_MESSAGE_CHARS, OpenAIMessage, OpenAIToolCall, build_openai_chained_messages,
    build_openai_responses_messages, cap_for_request, with_current_time,
};
use crate::sse::{ResponsesStreamState, SseOrBody, read_response_sse_cancellable};
use crate::stream::{
    LlmError, StreamAccumulator, StreamEvent, StreamingChatResponse, ThinkingDepth, ToolSchema,
};

const MAX_RESPONSES_RETRIES: usize = 3;

pub async fn stream_responses<F>(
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

    let mut include_summary = req.service.reasoning_summaries;
    let mut active_prev_id = req.previous_response_id.map(|s| s.to_string());

    for _attempt in 0..MAX_RESPONSES_RETRIES {
        match stream_responses_once(
            client,
            &req,
            active_prev_id.as_deref(),
            include_summary,
            cancel_rx,
            &mut on_event,
        )
        .await
        {
            Ok(res) => return Ok(res),
            Err(err) => {
                if active_prev_id.is_some() && err.rejected_previous_response_id() {
                    active_prev_id = None;
                    continue;
                }
                if include_summary && err.rejected_reasoning_summary() {
                    include_summary = false;
                    continue;
                }
                return Err(err);
            }
        }
    }

    Err(LlmError::Generic(
        "Responses API retries exhausted".to_string(),
    ))
}

pub(crate) fn compute_prompt_cache_key(model_id: &str, system_prompt: Option<&str>) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    model_id.hash(&mut h);
    if let Some(sys) = system_prompt {
        sys.chars().take(1024).collect::<String>().hash(&mut h);
    }
    format!("gestu-{:016x}", h.finish())
}

fn supports_native_tool_output_images(service_id: &str) -> bool {
    matches!(service_id, "openai" | "deepseek" | "meta")
}

fn resolve_responses_effort(
    service: &ServiceDef,
    model_id: &str,
    thinking_effort: &str,
) -> Option<String> {
    let raw = thinking_effort.trim().to_ascii_lowercase();
    let thinking = ThinkingDepth::from_wire(&raw);
    let scale = ReasoningEffortScale::for_service_and_model(service.id, model_id);
    if raw == "minimal" {
        return Some(scale.minimal().to_string());
    }
    if raw == "xhigh" {
        return Some(
            scale
                .xhigh()
                .or_else(|| scale.max())
                .unwrap_or_else(|| scale.high())
                .to_string(),
        );
    }
    if thinking == ThinkingDepth::Default
        && let Some(pinned) = service.default_responses_effort
    {
        return Some(pinned.to_string());
    }
    if thinking == ThinkingDepth::Default
        && matches!(
            scale,
            ReasoningEffortScale::MetaMuseSpark13 | ReasoningEffortScale::MetaMuseGlimmer15
        )
    {
        return Some(scale.medium().to_string());
    }
    if thinking == ThinkingDepth::Off
        && (service.reasoning_off_effort || scale.supports_off())
        && scale != ReasoningEffortScale::MetaMuseSpark13
    {
        return Some("none".to_string());
    }
    let s = match thinking {
        ThinkingDepth::Default | ThinkingDepth::Off => "",
        ThinkingDepth::Low => scale.low(),
        ThinkingDepth::Medium => scale.medium(),
        ThinkingDepth::High => scale.high(),
        ThinkingDepth::Max => scale.max().unwrap_or_else(|| scale.high()),
    };
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn build_responses_body(
    req: &StreamRequest<'_>,
    model_id: &str,
    previous_response_id: Option<&str>,
    include_reasoning_summary: bool,
) -> Value {
    let thinking = ThinkingDepth::from_wire(&req.credentials.thinking_effort);
    let effort = resolve_responses_effort(req.service, model_id, &req.credentials.thinking_effort);
    let embed_tool_images = supports_native_tool_output_images(req.service.id);

    let chained = previous_response_id.is_some() && req.service.previous_response_id;
    let prepped = with_current_time(
        &cap_for_request(req.messages, MAX_REQUEST_MESSAGE_CHARS),
        None,
    );

    let input_items = if chained {
        let tail = tail_after_last_response(&prepped);
        let wire = build_openai_chained_messages(req.service, tail, model_id);
        build_chained_input(&wire, embed_tool_images)
    } else {
        let wire = build_openai_responses_messages(
            req.service,
            &prepped,
            req.system_prompt,
            model_id,
            !req.tools.is_empty(),
            thinking,
        );
        let replay_required = req.service.encrypted_reasoning_replay
            || req.service.reasoning_summaries
            || req.service.reasoning_request_mode != ReasoningRequestMode::None;
        build_replay_input(
            &wire,
            req.service.encrypted_reasoning_replay,
            req.service.message_phase,
            req.service.typed_assistant_replay,
            replay_required,
            embed_tool_images,
        )
    };

    let mut body = json!({
        "stream": true,
        "input": input_items,
    });
    if !model_id.is_empty() {
        body["model"] = Value::String(model_id.to_string());
    }
    if chained {
        if let Some(pid) = previous_response_id {
            body["previous_response_id"] = Value::String(pid.to_string());
        }
        if let Some(inst) = req.system_prompt
            && !inst.trim().is_empty()
        {
            body["instructions"] = Value::String(inst.to_string());
        }
    } else {
        if req.service.responses_store {
            body["store"] = Value::Bool(false);
        }
        if req.service.encrypted_reasoning_replay {
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
    }

    if (effort.is_some() && req.service.accepts_reasoning_effort) || include_reasoning_summary {
        let mut r_obj = Map::new();
        if let Some(eff) = effort
            && req.service.accepts_reasoning_effort
        {
            r_obj.insert("effort".to_string(), Value::String(eff));
        }
        if include_reasoning_summary {
            r_obj.insert("summary".to_string(), Value::String("auto".to_string()));
        }
        body["reasoning"] = Value::Object(r_obj);
    }

    if !req.tools.is_empty() {
        body["tools"] = Value::Array(convert_tools(req.tools));
    }

    // OpenAI & Meta Responses prompt caching: supply a stable prompt_cache_key scoped to model +
    // static system prompt prefix so multi-turn sessions stay hot on the same cache shard.
    if matches!(req.service.id, "openai" | "meta") && !model_id.is_empty() {
        body["prompt_cache_key"] = Value::String(compute_prompt_cache_key(model_id, req.system_prompt));
    }

    body
}

async fn stream_responses_once<F>(
    client: &Client,
    req: &StreamRequest<'_>,
    previous_response_id: Option<&str>,
    include_reasoning_summary: bool,
    cancel_rx: Option<&watch::Receiver<bool>>,
    on_event: &mut F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    let model_id = if req.credentials.model_id.trim().is_empty() {
        req.service.default_model.unwrap_or("").to_string()
    } else {
        req.credentials.model_id.trim().to_string()
    };

    let body = build_responses_body(
        req,
        &model_id,
        previous_response_id,
        include_reasoning_summary,
    );

    let url = responses_endpoint(req.service, req.credentials);
    let key = req.credentials.api_key.trim();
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
    if !status.is_success() {
        let err_body = resp.text().await.unwrap_or_default();
        return Err(LlmError::from_status_with_retry_after(
            status.as_u16(),
            err_body,
            retry_after,
        ));
    }

    let mut decoder_state = ResponsesStreamState::default();
    let mut accumulator = StreamAccumulator::new();

    let outcome = read_response_sse_cancellable(resp, cancel_rx, |ev| {
        if ev.data.trim() == "[DONE]" {
            return Ok(());
        }
        let Ok(payload) = serde_json::from_str::<Value>(&ev.data) else {
            warn!("dropped malformed responses SSE chunk");
            return Ok(());
        };
        let events = decode_responses_payload(&payload, &mut decoder_state)?;
        for stream_ev in events {
            accumulator.apply(&stream_ev);
            on_event(stream_ev);
        }
        Ok(())
    })
    .await?;

    match outcome {
        SseOrBody::Streamed => Ok(accumulator.finish(true, decoder_state.response_id, None)),
        SseOrBody::WholeBody(raw) => {
            let val: Value = serde_json::from_str(&raw)
                .map_err(|e| LlmError::Generic(format!("Invalid Responses JSON: {e}")))?;
            let resp_id = val
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let mut text = String::new();
            let mut calls = Vec::new();
            if let Some(output) = val.get("output").and_then(|o| o.as_array()) {
                for item in output {
                    match item.get("type").and_then(|t| t.as_str()) {
                        Some("message") => {
                            if let Some(parts) = item.get("content").and_then(|c| c.as_array()) {
                                for p in parts {
                                    if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                                        text.push_str(t);
                                    }
                                }
                            }
                        }
                        Some("function_call") => {
                            let id = item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let name = item
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let arguments = item
                                .get("arguments")
                                .and_then(|v| v.as_str())
                                .unwrap_or("{}")
                                .to_string();
                            calls.push(gestu_storage::models::ToolCallRecord {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                                responses_reasoning_items: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
            Ok(StreamingChatResponse {
                text,
                reasoning: None,
                tool_calls: calls,
                usage: Default::default(),
                streamed: false,
                responses_id: resp_id,
                updated_quota: None,
                timings: None,
            })
        }
    }
}

fn convert_tools(tools: &[ToolSchema]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
                "strict": false,
            })
        })
        .collect()
}

fn tail_after_last_response(messages: &[ChatMessage]) -> &[ChatMessage] {
    if let Some(idx) = messages.iter().rposition(|m| m.responses_id.is_some()) {
        &messages[idx + 1..]
    } else {
        messages
    }
}

fn decode_responses_payload(
    payload: &Value,
    state: &mut ResponsesStreamState,
) -> Result<Vec<StreamEvent>, LlmError> {
    check_responses_failure(payload)?;
    let mut events = Vec::new();
    let kind = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "response.created" | "response.in_progress" => {
            let r = payload.get("response").unwrap_or(payload);
            if let Some(id) = r.get("id").and_then(|v| v.as_str()) {
                state.record_response_id(id.to_string());
            }
        }
        "response.output_text.delta" | "response.refusal.delta" => {
            if let Some(d) = payload.get("delta").and_then(|v| v.as_str())
                && !d.is_empty()
            {
                events.push(StreamEvent::Text(d.to_string()));
            }
        }
        "response.reasoning_summary_text.delta"
        | "response.reasoning_text.delta"
        | "response.reasoning.delta" => {
            if let Some(d) = payload.get("delta").and_then(|v| v.as_str())
                && !d.is_empty()
            {
                events.push(StreamEvent::Reasoning(d.to_string()));
            }
        }
        "response.content_part.delta" => {
            if let Some(ev) = decode_content_part_delta(payload) {
                events.push(ev);
            }
        }
        "response.output_item.added" => {
            let item = payload.get("item");
            if item.and_then(|i| i.get("type")).and_then(|v| v.as_str()) == Some("function_call") {
                let item = item.unwrap();
                let index = payload
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let id = item
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let whole_args = item
                    .get("arguments")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty() && *s != "{}")
                    .map(|s| s.to_string());
                state.note_call_index(index, whole_args.is_some());
                events.push(StreamEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta: whole_args,
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
            }
        }
        "response.function_call_arguments.delta" => {
            let index = payload
                .get("output_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            state.note_args_delta(index);
            if let Some(d) = payload.get("delta").and_then(|v| v.as_str()) {
                events.push(StreamEvent::ToolCallDelta {
                    index,
                    id: None,
                    name: None,
                    arguments_delta: Some(d.to_string()),
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
            }
        }
        "response.function_call_arguments.done" => {
            let index = payload
                .get("output_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            if let Some(whole) = payload
                .get("arguments")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                && state.try_claim_whole_args(index)
            {
                events.push(StreamEvent::ToolCallDelta {
                    index,
                    id: None,
                    name: None,
                    arguments_delta: Some(whole.to_string()),
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
            }
        }
        "response.output_item.done" => {
            let index = payload
                .get("output_index")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            if let Some(item) = payload.get("item") {
                if let Some(r_item) = replayable_item_from_output(item) {
                    let key = r_item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("index:{index}"));
                    state.insert_reasoning_item(key, r_item);
                }
                if item.get("type").and_then(|v| v.as_str()) == Some("function_call")
                    && let Some(whole) = item
                        .get("arguments")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    && state.try_claim_whole_args(index)
                {
                    events.push(StreamEvent::ToolCallDelta {
                        index,
                        id: None,
                        name: None,
                        arguments_delta: Some(whole.to_string()),
                        thought_signature: None,
                        responses_reasoning_items: None,
                    });
                }
            }
        }
        "response.completed" | "response.done" => {
            let response = payload.get("response").unwrap_or(payload);
            check_responses_failure(response)?;
            if let Some(id) = response.get("id").and_then(|v| v.as_str()) {
                state.record_response_id(id.to_string());
            }
            if let Some(output) = response.get("output").and_then(|v| v.as_array()) {
                for (idx, item) in output.iter().enumerate() {
                    if let Some(r_item) = replayable_item_from_output(item) {
                        let key = r_item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("index:{idx}"));
                        state.insert_reasoning_item(key, r_item);
                    }
                }
            }
            if let Some(u) = response.get("usage") {
                let input = u.get("input_tokens").and_then(|v| v.as_i64());
                let output = u.get("output_tokens").and_then(|v| v.as_i64());
                let cached = u
                    .get("input_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(|v| v.as_i64())
                    .or_else(|| u.get("prompt_cache_hit_tokens").and_then(|v| v.as_i64()));
                let miss = cached.and_then(|c| input.map(|tot| (tot - c).max(0)));
                events.push(StreamEvent::Usage {
                    input_tokens: input,
                    output_tokens: output,
                    cache_hit_tokens: cached,
                    cache_miss_tokens: miss,
                });
            }
        }
        _ => {}
    }

    if let Some((idx, items)) = state.take_unpublished_reasoning() {
        events.push(StreamEvent::ToolCallDelta {
            index: idx,
            id: None,
            name: None,
            arguments_delta: None,
            thought_signature: None,
            responses_reasoning_items: Some(items),
        });
    }

    Ok(events)
}

fn check_responses_failure(payload: &Value) -> Result<(), LlmError> {
    let kind = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let resp = payload.get("response").unwrap_or(payload);
    let status = resp.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let error = resp
        .get("error")
        .filter(|v| !v.is_null())
        .or_else(|| payload.get("error").filter(|v| !v.is_null()));

    if !matches!(
        kind,
        "response.failed" | "response.incomplete" | "error" | "response.error"
    ) && !matches!(status, "failed" | "incomplete")
        && error.is_none()
    {
        return Ok(());
    }

    let detail = error
        .and_then(|e| e.get("message").and_then(|v| v.as_str()))
        .or_else(|| payload.get("message").and_then(|v| v.as_str()))
        .or_else(|| {
            resp.get("incomplete_details")
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("unknown error");
    Err(LlmError::Generic(format!("OpenAI Responses: {detail}")))
}

fn decode_content_part_delta(payload: &Value) -> Option<StreamEvent> {
    let delta = payload.get("delta")?;
    let text = delta
        .as_str()
        .or_else(|| {
            delta
                .get("text")
                .or_else(|| delta.get("content"))
                .or_else(|| delta.get("delta"))
                .and_then(|v| v.as_str())
        })
        .or_else(|| payload.get("text").and_then(|v| v.as_str()))?;
    if text.is_empty() {
        return None;
    }
    let kind = delta
        .get("type")
        .or_else(|| payload.get("part_type"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if kind.contains("reasoning") || kind.contains("thinking") {
        Some(StreamEvent::Reasoning(text.to_string()))
    } else {
        Some(StreamEvent::Text(text.to_string()))
    }
}

fn replayable_item_from_output(item: &Value) -> Option<Map<String, Value>> {
    if item.get("type").and_then(|v| v.as_str()) != Some("reasoning") {
        return None;
    }
    let has_encrypted = item
        .get("encrypted_content")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty());
    let has_content = item
        .get("content")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    if !has_encrypted && !has_content {
        return None;
    }
    let obj = item.as_object()?;
    let mut kept = Map::new();
    for k in [
        "type",
        "id",
        "summary",
        "encrypted_content",
        "content",
        "status",
    ] {
        if let Some(v) = obj.get(k) {
            kept.insert(k.to_string(), v.clone());
        }
    }
    Some(kept)
}

fn is_synthetic_inline_screenshot_note(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("Desktop view.")
        || trimmed.starts_with("Browser view")
        || trimmed.starts_with("Inline image attached from fs_read.")
}

fn try_fold_inline_screenshot_into_tool_outputs(
    items: &mut [Value],
    msg: &OpenAIMessage,
) -> bool {
    if msg.role != "user" {
        return false;
    }
    let Some(Value::Array(parts)) = msg.content.as_ref() else {
        return false;
    };
    let converted = convert_user_content(Some(&Value::Array(parts.clone())));
    let mut image_parts = Vec::new();
    let mut note_parts = Vec::new();
    for p in converted {
        match p.get("type").and_then(|v| v.as_str()) {
            Some("input_image") => image_parts.push(p),
            Some("input_text") => {
                if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                    note_parts.push(t.to_string());
                }
            }
            _ => {}
        }
    }
    if image_parts.is_empty() {
        return false;
    }
    let combined_note = note_parts.join("\n");
    if !is_synthetic_inline_screenshot_note(&combined_note) {
        return false;
    }

    // Find the trailing contiguous run of `function_call_output` items.
    let mut run_start = items.len();
    while run_start > 0
        && items[run_start - 1]
            .get("type")
            .and_then(|v| v.as_str())
            == Some("function_call_output")
    {
        run_start -= 1;
    }
    if run_start == items.len() {
        return false;
    }

    // Prefer the earliest string-output tool in the run that references `_inline_image_path`,
    // falling back to the last string-output tool in the run.
    let target_idx = (run_start..items.len())
        .find(|&i| {
            items[i]
                .get("output")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.contains("_inline_image_path"))
        })
        .or_else(|| {
            (run_start..items.len())
                .rev()
                .find(|&i| items[i].get("output").is_some_and(|v| v.is_string()))
        });

    let Some(idx) = target_idx else {
        return false;
    };
    let tool_text = items[idx]
        .get("output")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let merged_text = if combined_note.trim().is_empty() {
        tool_text
    } else if tool_text.is_empty() {
        combined_note
    } else {
        format!("{tool_text}\n{combined_note}")
    };
    let mut out_parts = Vec::with_capacity(1 + image_parts.len());
    out_parts.push(json!({ "type": "input_text", "text": merged_text }));
    out_parts.extend(image_parts);
    items[idx]["output"] = Value::Array(out_parts);
    true
}

fn build_chained_input(messages: &[OpenAIMessage], embed_tool_images: bool) -> Value {
    let mut items = Vec::new();
    for msg in messages {
        if msg.role == "tool" {
            items.push(function_call_output_item(msg));
            continue;
        }
        if msg.role == "assistant" {
            let txt = assistant_text(msg);
            if !txt.is_empty() {
                items.push(json!({ "role": "assistant", "content": txt }));
            }
            if let Some(calls) = &msg.tool_calls {
                for c in calls {
                    items.push(function_call_input_item(c));
                }
            }
        } else {
            if embed_tool_images && try_fold_inline_screenshot_into_tool_outputs(&mut items, msg) {
                continue;
            }
            let content = convert_user_content(msg.content.as_ref());
            if !content.is_empty() {
                items.push(json!({ "role": msg.role, "content": content }));
            }
        }
    }
    Value::Array(items)
}

fn build_replay_input(
    messages: &[OpenAIMessage],
    encrypted_replay: bool,
    message_phase: bool,
    typed_assistant_replay: bool,
    reasoning_replay_required: bool,
    embed_tool_images: bool,
) -> Value {
    let mut items = Vec::new();
    let mut idx = 0;
    while idx < messages.len() {
        let msg = &messages[idx];
        match msg.role.as_str() {
            "tool" => {
                items.push(function_call_output_item(msg));
                idx += 1;
            }
            "assistant" => {
                let calls = msg.tool_calls.as_deref().unwrap_or(&[]);
                if calls.is_empty() {
                    if reasoning_replay_required
                        && !encrypted_replay
                        && let Some(rc) = msg
                            .reasoning_content
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                    {
                        items.push(json!({
                            "type": "reasoning",
                            "content": [{ "type": "reasoning_text", "text": rc }]
                        }));
                    }
                    let txt = assistant_text(msg);
                    if !txt.is_empty() {
                        items.push(assistant_message_item(
                            &txt,
                            false,
                            message_phase,
                            typed_assistant_replay,
                        ));
                    }
                    idx += 1;
                    continue;
                }

                let mut replay_items = Vec::new();
                for c in calls {
                    if let Some(raw_items) = &c.responses_reasoning_items {
                        for ri in raw_items {
                            if let Some(norm) = normalize_replay_item(ri, encrypted_replay) {
                                replay_items.push(Value::Object(norm));
                            }
                        }
                    }
                }
                if replay_items.is_empty()
                    && !encrypted_replay
                    && let Some(rc) = msg
                        .reasoning_content
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                {
                    replay_items.push(json!({
                        "type": "reasoning",
                        "content": [{ "type": "reasoning_text", "text": rc }]
                    }));
                }
                let has_unreplayable_state = msg
                    .reasoning_content
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                    || calls.iter().any(|c| {
                        c.responses_reasoning_items
                            .as_ref()
                            .is_some_and(|v| !v.is_empty())
                    });

                if replay_items.is_empty() && reasoning_replay_required && has_unreplayable_state {
                    let call_ids: HashSet<&str> = calls.iter().map(|c| c.id.as_str()).collect();
                    let mut next = idx + 1;
                    let mut folded_lines = Vec::new();
                    while next < messages.len() && messages[next].role == "tool" {
                        let f = &messages[next];
                        let fid = f.tool_call_id.as_deref().unwrap_or("");
                        if !call_ids.contains(fid) {
                            break;
                        }
                        let name = calls
                            .iter()
                            .find(|c| c.id == fid)
                            .map(|c| c.function.name.as_str())
                            .unwrap_or("tool");
                        let out_txt = assistant_text(f);
                        folded_lines.push(format!("- {name}: {out_txt}"));
                        next += 1;
                    }
                    let txt = assistant_text(msg);
                    if !txt.is_empty() {
                        items.push(assistant_message_item(
                            &txt,
                            false,
                            message_phase,
                            typed_assistant_replay,
                        ));
                    }
                    if !folded_lines.is_empty() {
                        items.push(json!({
                            "role": "user",
                            "content": [{ "type": "input_text", "text": format!("Tool results:\n{}", folded_lines.join("\n")) }]
                        }));
                    }
                    idx = next;
                } else {
                    items.extend(replay_items);
                    let txt = assistant_text(msg);
                    if !txt.is_empty() {
                        items.push(assistant_message_item(
                            &txt,
                            true,
                            message_phase,
                            typed_assistant_replay,
                        ));
                    }
                    for c in calls {
                        items.push(function_call_input_item(c));
                    }
                    idx += 1;
                }
            }
            _ => {
                if embed_tool_images && try_fold_inline_screenshot_into_tool_outputs(&mut items, msg)
                {
                    idx += 1;
                    continue;
                }
                let content = convert_user_content(msg.content.as_ref());
                if !content.is_empty() {
                    items.push(json!({ "role": msg.role, "content": content }));
                }
                idx += 1;
            }
        }
    }
    Value::Array(items)
}

fn normalize_replay_item(
    raw: &Map<String, Value>,
    encrypted_replay: bool,
) -> Option<Map<String, Value>> {
    if raw.get("type").and_then(|v| v.as_str()) != Some("reasoning") {
        return None;
    }
    let id = raw
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("rs_"));
    let mut out = Map::new();
    out.insert("type".to_string(), Value::String("reasoning".to_string()));
    if let Some(id_val) = id {
        out.insert("id".to_string(), Value::String(id_val.to_string()));
    }
    if encrypted_replay {
        let enc = raw
            .get("encrypted_content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())?;
        out.insert(
            "summary".to_string(),
            raw.get("summary")
                .cloned()
                .filter(|v| v.is_array())
                .unwrap_or_else(|| Value::Array(Vec::new())),
        );
        out.insert(
            "encrypted_content".to_string(),
            Value::String(enc.to_string()),
        );
        Some(out)
    } else {
        let content = raw
            .get("content")
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))?;
        out.insert("content".to_string(), content.clone());
        Some(out)
    }
}

fn assistant_message_item(
    text: &str,
    has_calls: bool,
    message_phase: bool,
    typed_assistant_replay: bool,
) -> Value {
    let content = if typed_assistant_replay {
        json!([{ "type": "output_text", "text": text }])
    } else {
        Value::String(text.to_string())
    };
    let mut obj = Map::new();
    obj.insert("role".to_string(), Value::String("assistant".to_string()));
    obj.insert("content".to_string(), content);
    if has_calls && message_phase {
        obj.insert("phase".to_string(), Value::String("commentary".to_string()));
    }
    Value::Object(obj)
}

fn assistant_text(msg: &OpenAIMessage) -> String {
    match msg.content.as_ref() {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn function_call_input_item(c: &OpenAIToolCall) -> Value {
    json!({
        "type": "function_call",
        "call_id": c.id,
        "name": c.function.name,
        "arguments": c.function.arguments,
    })
}

fn function_call_output_item(msg: &OpenAIMessage) -> Value {
    let output = match msg.content.as_ref() {
        Some(Value::Array(parts)) => {
            let converted = convert_user_content(Some(&Value::Array(parts.clone())));
            if converted.is_empty() {
                Value::String(String::new())
            } else {
                Value::Array(converted)
            }
        }
        _ => Value::String(assistant_text(msg)),
    };
    json!({
        "type": "function_call_output",
        "call_id": msg.tool_call_id.as_deref().unwrap_or(""),
        "output": output,
    })
}

fn convert_user_content(content: Option<&Value>) -> Vec<Value> {
    match content {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => {
            if s.is_empty() {
                Vec::new()
            } else {
                vec![json!({ "type": "input_text", "text": s })]
            }
        }
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|part| match part.get("type").and_then(|v| v.as_str()) {
                Some("text") => part
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|t| json!({ "type": "input_text", "text": t })),
                Some("image_url") => part.get("image_url").and_then(|v| {
                    let url = v.get("url").and_then(|u| u.as_str())?;
                    let detail = v.get("detail").and_then(|d| d.as_str()).unwrap_or("high");
                    Some(json!({
                        "type": "input_image",
                        "image_url": url,
                        "detail": detail,
                    }))
                }),
                Some("file") => part.get("file").map(|f| {
                    json!({
                        "type": "input_file",
                        "filename": f.get("filename").and_then(|v| v.as_str()).unwrap_or("document.pdf"),
                        "file_data": f.get("file_data").and_then(|v| v.as_str()).unwrap_or(""),
                    })
                }),
                _ => None,
            })
            .collect(),
        Some(other) => vec![json!({ "type": "input_text", "text": other.to_string() })],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::service_by_id;
    use gestu_storage::models::{ChatRole, MessagePart};

    fn make_msg(role: ChatRole, parts: Vec<MessagePart>) -> ChatMessage {
        ChatMessage {
            id: "m".into(),
            role,
            parts,
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        }
    }

    #[test]
    fn deepseek_flash_responses_preserves_zero_reasoning_tool_turn_with_exact_call_id() {
        let svc = service_by_id("deepseek");
        let history = vec![
            make_msg(ChatRole::User, vec![MessagePart::Text("Check cart".into())]),
            make_msg(
                ChatRole::Assistant,
                vec![MessagePart::ToolCall {
                    id: "call_00_yj6v4F3Ko3QS7sHip5a60950".into(),
                    name: "browser_navigate".into(),
                    arguments: "{\"url\":\"https://example.com\"}".into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                }],
            ),
            make_msg(
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some("call_00_yj6v4F3Ko3QS7sHip5a60950".into()),
                    tool_name: Some("browser_navigate".into()),
                    content: "{\"ok\":true}".into(),
                    duration_ms: Some(120),
                }],
            ),
        ];

        let wire = build_openai_responses_messages(
            &svc,
            &history,
            Some("sys"),
            "deepseek-flash",
            true,
            ThinkingDepth::High,
        );
        let input = build_replay_input(&wire, false, false, false, true, true);
        let items = input.as_array().expect("input array");

        // Must retain structured function_call + function_call_output with exact call_id
        // instead of folding into a synthetic user message.
        assert!(
            items.iter().any(|it| {
                it.get("type").and_then(|v| v.as_str()) == Some("function_call")
                    && it.get("call_id").and_then(|v| v.as_str())
                        == Some("call_00_yj6v4F3Ko3QS7sHip5a60950")
            }),
            "expected preserved function_call item, got: {items:?}"
        );
        assert!(
            items.iter().any(|it| {
                it.get("type").and_then(|v| v.as_str()) == Some("function_call_output")
                    && it.get("call_id").and_then(|v| v.as_str())
                        == Some("call_00_yj6v4F3Ko3QS7sHip5a60950")
            }),
            "expected preserved function_call_output item, got: {items:?}"
        );
        assert!(
            !items.iter().any(|it| it
                .to_string()
                .contains("reasoning trace for the calls below")),
            "must not fold zero-reasoning Responses API tool call into synthetic user message"
        );
    }

    #[test]
    fn deepseek_flash_responses_replays_interleaved_reasoning_without_summary() {
        let svc = service_by_id("deepseek");
        assert!(!svc.reasoning_summaries);

        let mut raw_reasoning = Map::new();
        raw_reasoning.insert("type".into(), Value::String("reasoning".into()));
        raw_reasoning.insert("summary".into(), json!([]));
        raw_reasoning.insert(
            "content".into(),
            json!([{ "type": "reasoning_text", "text": "Need to search both files." }]),
        );

        let history = vec![
            make_msg(
                ChatRole::User,
                vec![MessagePart::Text("Inspect repo".into())],
            ),
            make_msg(
                ChatRole::Assistant,
                vec![
                    MessagePart::Reasoning("Need to search both files.".into()),
                    MessagePart::ToolCall {
                        id: "call_00_a".into(),
                        name: "fs_read".into(),
                        arguments: "{\"path\":\"a.rs\"}".into(),
                        thought_signature: None,
                        responses_reasoning_items: Some(vec![raw_reasoning]),
                    },
                    MessagePart::ToolCall {
                        id: "call_00_b".into(),
                        name: "fs_read".into(),
                        arguments: "{\"path\":\"b.rs\"}".into(),
                        thought_signature: None,
                        responses_reasoning_items: None,
                    },
                ],
            ),
            make_msg(
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some("call_00_a".into()),
                    tool_name: Some("fs_read".into()),
                    content: "fn a() {}".into(),
                    duration_ms: Some(4),
                }],
            ),
            make_msg(
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some("call_00_b".into()),
                    tool_name: Some("fs_read".into()),
                    content: "fn b() {}".into(),
                    duration_ms: Some(5),
                }],
            ),
        ];

        let wire = build_openai_responses_messages(
            &svc,
            &history,
            None,
            "deepseek-flash",
            true,
            ThinkingDepth::Default,
        );
        let input = build_replay_input(&wire, false, false, false, true, true);
        let items = input.as_array().expect("input array");

        let reasoning_item = items
            .iter()
            .find(|it| it.get("type").and_then(|v| v.as_str()) == Some("reasoning"))
            .expect("reasoning item should be replayed");
        assert!(
            reasoning_item.get("summary").is_none(),
            "plaintext reasoning replay should omit unsupported summary field: {reasoning_item}"
        );
        let call_count = items
            .iter()
            .filter(|it| it.get("type").and_then(|v| v.as_str()) == Some("function_call"))
            .count();
        let out_count = items
            .iter()
            .filter(|it| it.get("type").and_then(|v| v.as_str()) == Some("function_call_output"))
            .count();
        assert_eq!(call_count, 2);
        assert_eq!(out_count, 2);
    }

    #[test]
    fn responses_sends_meta_prompt_cache_key_high_detail_and_native_tool_output_images() {
        use crate::stream::ServiceCredentials;
        use gestu_storage::models::Attachment;

        let meta = service_by_id("meta");
        let deepseek = service_by_id("deepseek");
        let shot = Attachment {
            file_name: Some("desktop_screenshot.jpg".into()),
            mime_type: "image/jpeg".into(),
            size_bytes: 4,
            data: "AAAA".into(),
            uri: None,
        };
        let history = vec![
            make_msg(
                ChatRole::User,
                vec![MessagePart::Text("Inspect Task Manager".into())],
            ),
            make_msg(
                ChatRole::Assistant,
                vec![MessagePart::ToolCall {
                    id: "call_obs_1".into(),
                    name: "desktop_observe".into(),
                    arguments: "{}".into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                }],
            ),
            make_msg(
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some("call_obs_1".into()),
                    tool_name: Some("desktop_observe".into()),
                    content: r#"{"ok":true,"_inline_image_path":"gestu-frame:1.jpg"}"#.into(),
                    duration_ms: Some(15),
                }],
            ),
            ChatMessage {
                attachments: vec![shot],
                status_note: true,
                ..make_msg(
                    ChatRole::User,
                    vec![MessagePart::Text(
                        "Desktop view. Use its frame_id and coord_space='screenshot'.".into(),
                    )],
                )
            },
        ];

        // Meta Responses sends prompt_cache_key, pins Default effort to "medium", and embeds
        // input_image (with detail: "high") directly inside function_call_output.
        let meta_creds = ServiceCredentials {
            api_key: "sk-meta".into(),
            model_id: "muse-ember-1.1".into(),
            ..Default::default()
        };
        let meta_req = StreamRequest {
            service: &meta,
            credentials: &meta_creds,
            messages: &history,
            system_prompt: Some("You are Gestu."),
            tools: &[],
            previous_response_id: None,
            request_timeout: None,
        };
        let meta_body = build_responses_body(&meta_req, "muse-ember-1.1", None, true);
        assert!(
            meta_body["prompt_cache_key"]
                .as_str()
                .is_some_and(|k| k.starts_with("gestu-")),
            "expected prompt_cache_key for Meta: {meta_body}"
        );
        assert_eq!(meta_body["reasoning"]["effort"], json!("medium"));

        let items = meta_body["input"].as_array().expect("input array");
        let fco = items
            .iter()
            .find(|it| it.get("type") == Some(&json!("function_call_output")))
            .expect("function_call_output item");
        let out_arr = fco["output"]
            .as_array()
            .expect("native array output with embedded input_image");
        assert!(out_arr.iter().any(|p| {
            p.get("type") == Some(&json!("input_image")) && p.get("detail") == Some(&json!("high"))
        }));
        // Synthetic inline screenshot user message was folded natively — only the initial user turn remains.
        let user_count = items
            .iter()
            .filter(|it| it.get("role") == Some(&json!("user")))
            .count();
        assert_eq!(user_count, 1, "must not leave synthetic user message after folding: {items:?}");

        // Effort token verification across Meta Muse & DeepSeek.
        assert_eq!(
            resolve_responses_effort(&meta, "muse-ember-1.1", "minimal").as_deref(),
            Some("minimal")
        );
        assert_eq!(
            resolve_responses_effort(&meta, "muse-ember-1.1", "xhigh").as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            resolve_responses_effort(&meta, "muse-ember-1.1", "max").as_deref(),
            Some("max")
        );
        assert_eq!(
            resolve_responses_effort(&meta, "muse-ember-1.1", "off"),
            None,
            "must never send 'none' to always-on Meta Muse"
        );
        assert_eq!(
            resolve_responses_effort(&deepseek, "deepseek-v4", "minimal").as_deref(),
            Some("low")
        );
        assert_eq!(
            resolve_responses_effort(&deepseek, "deepseek-v4", "off").as_deref(),
            Some("none")
        );
    }
}
