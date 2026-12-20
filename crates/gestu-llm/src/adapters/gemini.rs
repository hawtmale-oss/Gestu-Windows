use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::warn;

use crate::adapters::{StreamRequest, parse_retry_after_secs};
use crate::messages::{
    MAX_REQUEST_MESSAGE_CHARS, build_gemini_contents, cap_for_request, with_current_time,
};
use crate::sse::{SseOrBody, read_response_sse_cancellable};
use crate::stream::{
    LlmError, StreamAccumulator, StreamEvent, StreamingChatResponse, ThinkingDepth,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiChunkDto {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(default)]
    usage_metadata: Option<GeminiUsageMetadata>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiContentResp>,
}

#[derive(Debug, Deserialize)]
struct GeminiContentResp {
    #[serde(default)]
    parts: Vec<GeminiPartResp>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiPartResp {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(default)]
    function_call: Option<GeminiFunctionCallResp>,
    #[serde(default)]
    thought_signature: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GeminiFunctionCallResp {
    name: String,
    #[serde(default)]
    args: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiUsageMetadata {
    #[serde(default)]
    prompt_token_count: Option<i64>,
    #[serde(default)]
    candidates_token_count: Option<i64>,
    #[serde(default)]
    cached_content_token_count: Option<i64>,
}

pub async fn stream_gemini<F>(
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
            "Gemini API key is missing".to_string(),
        ));
    }
    let raw_model = req.credentials.model_id.trim();
    let model_id = raw_model.strip_prefix("models/").unwrap_or(raw_model);
    let model_id = if model_id.is_empty() {
        req.service.default_model.unwrap_or("gemini-4-hydrogen")
    } else {
        model_id
    };

    let prepped = with_current_time(
        &cap_for_request(req.messages, MAX_REQUEST_MESSAGE_CHARS),
        None,
    );
    let contents = build_gemini_contents(&prepped);

    let mut body = json!({
        "contents": contents,
    });
    if let Some(sys) = req.system_prompt
        && !sys.trim().is_empty()
    {
        body["systemInstruction"] = json!({ "parts": [{ "text": sys }] });
    }
    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": decls }]);
    }

    let thinking = ThinkingDepth::from_wire(&req.credentials.thinking_effort);
    if let Some(budget) = thinking.gemini_budget_tokens() {
        let thinking_cfg = if budget > 0 {
            json!({ "thinkingBudget": budget, "includeThoughts": true })
        } else {
            json!({ "thinkingBudget": 0 })
        };
        body["generationConfig"] = json!({
            "thinkingConfig": thinking_cfg
        });
    }

    let base_prefix = if req.credentials.base_url.trim().is_empty() {
        req.service.chat_url.to_string()
    } else {
        let b = req.credentials.base_url.trim().trim_end_matches('/');
        if b.ends_with("/models") {
            format!("{b}/")
        } else {
            format!("{b}/models/")
        }
    };
    let url = format!("{base_prefix}{model_id}:streamGenerateContent?alt=sse");

    let http_req = client.post(&url).header("x-goog-api-key", key).json(&body);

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
    let mut calls_so_far = 0usize;

    let sse_outcome = read_response_sse_cancellable(resp, cancel_rx, |ev| {
        if ev.data.trim().is_empty() {
            return Ok(());
        }
        let chunk = match serde_json::from_str::<GeminiChunkDto>(&ev.data) {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "dropped malformed gemini SSE chunk");
                return Ok(());
            }
        };
        let events = chunk_to_events(chunk, &mut calls_so_far);
        for stream_ev in events {
            accumulator.apply(&stream_ev);
            on_event(stream_ev);
        }
        Ok(())
    })
    .await?;

    match sse_outcome {
        SseOrBody::Streamed => Ok(accumulator.finish(true, None, None)),
        SseOrBody::WholeBody(raw) => {
            let chunk: GeminiChunkDto = serde_json::from_str(&raw)
                .map_err(|e| LlmError::Generic(format!("Invalid Gemini JSON: {e}")))?;
            let mut tmp_calls = 0usize;
            for ev in chunk_to_events(chunk, &mut tmp_calls) {
                accumulator.apply(&ev);
            }
            Ok(accumulator.finish(false, None, None))
        }
    }
}

fn chunk_to_events(chunk: GeminiChunkDto, calls_so_far: &mut usize) -> Vec<StreamEvent> {
    let mut out = Vec::new();
    if let Some(u) = chunk.usage_metadata {
        let hit = u.cached_content_token_count;
        let miss = hit.and_then(|h| u.prompt_token_count.map(|tot| (tot - h).max(0)));
        out.push(StreamEvent::Usage {
            input_tokens: u.prompt_token_count,
            output_tokens: u.candidates_token_count,
            cache_hit_tokens: hit,
            cache_miss_tokens: miss,
        });
    }
    if let Some(parts) = chunk
        .candidates
        .into_iter()
        .next()
        .and_then(|c| c.content)
        .map(|c| c.parts)
    {
        for part in parts {
            if let Some(text) = part.text.filter(|s| !s.is_empty()) {
                if part.thought == Some(true) {
                    out.push(StreamEvent::Reasoning(text));
                } else {
                    out.push(StreamEvent::Text(text));
                }
            }
            if let Some(fc) = part.function_call {
                let idx = *calls_so_far;
                *calls_so_far += 1;
                let args = fc.args.map(|v| v.to_string());
                out.push(StreamEvent::ToolCallDelta {
                    index: idx,
                    id: None,
                    name: Some(fc.name),
                    arguments_delta: args,
                    thought_signature: part.thought_signature,
                    responses_reasoning_items: None,
                });
            }
        }
    }
    out
}
