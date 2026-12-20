//! Local inference engines for Basalt/Adamant (`.basalt`) and HuggingFace SafeTensors
//! directories (`config.json` + `*.safetensors`), plus the unified [`LocalModelManager`] that
//! dispatches seamlessly across GGUF (`llama-server`), Basalt (`basalt.exe`), and SafeTensors
//! (`mistralrs-server` / custom runner) over loopback OpenAI `/v1/chat/completions`.

use std::collections::BTreeMap;
use std::net::TcpListener as StdTcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use crate::runtime_memory::{self, MemoryEvents, Monitor};
use futures::StreamExt;
use gestu_storage::models::{ChatMessage, ToolCallRecord};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::adapters::{
    DEFAULT_SSE_CHUNK_IDLE_TIMEOUT, StreamRequest, effective_first_byte_timeout,
    send_with_first_byte_timeout,
};
use crate::local_llama::{
    ChildPidCallback, DEFAULT_IDLE_UNLOAD_MINUTES, HardwareBackend, LOOPBACK_HOST,
    LocalEngineState, LocalEngineStatusSnapshot, LocalLlamaEngine, LocalLlamaError,
    LocalModelEntry, PORT_SCAN_RANGE,
};
use crate::local_models::{
    DiscoveredLocalModel, LocalModelFormat, discover_all_local_models_in,
    discover_unified_local_model_entries_in, find_sibling_basalt_pack, parse_safetensors_config,
    requires_basalt_delegation, resolve_local_model_in,
};
use crate::messages::{
    MAX_REQUEST_MESSAGE_CHARS, OpenAIMessage, cap_for_request, sanitize_tool_messages,
    to_openai_message, with_current_time,
};
use crate::sse::SseDecoder;
use crate::stream::{
    LlmError, StreamAccumulator, StreamEvent, StreamingChatResponse, ThinkingDepth, TokenUsage,
    ToolSchema,
};
use crate::{lock_recover, read_recover, write_recover};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const DEFAULT_BASALT_PORT: u16 = 8190;
pub const DEFAULT_SAFETENSORS_PORT: u16 = 8290;

const DEFAULT_ENGINE_HEALTH_TIMEOUT: Duration = Duration::from_secs(600);
const DEFAULT_ENGINE_HEALTH_POLL: Duration = Duration::from_millis(250);
const DEFAULT_ENGINE_PROBE_TIMEOUT: Duration = Duration::from_millis(2_000);
const DEFAULT_ENGINE_SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

// -----------------------------------------------------------------------------
// Shared loopback & OpenAI streaming helpers
// -----------------------------------------------------------------------------

fn find_free_loopback_port(start_port: u16) -> Option<u16> {
    let end = start_port.saturating_add(PORT_SCAN_RANGE);
    for port in start_port..end {
        if StdTcpListener::bind((LOOPBACK_HOST, port)).is_ok() {
            return Some(port);
        }
    }
    StdTcpListener::bind((LOOPBACK_HOST, 0))
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|addr| addr.port())
}

fn generate_loopback_api_key() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn is_cancelled(cancel_rx: Option<&watch::Receiver<bool>>) -> bool {
    cancel_rx.is_some_and(|rx| *rx.borrow())
}

async fn wait_for_cancelled(cancel_rx: Option<&watch::Receiver<bool>>) {
    let Some(rx) = cancel_rx else {
        std::future::pending::<()>().await;
        return;
    };
    let mut cloned = rx.clone();
    if *cloned.borrow() {
        return;
    }
    while cloned.changed().await.is_ok() {
        if *cloned.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Applies thinking controls understood by Basalt/Adamant (`reasoning_effort` and
/// `reasoning_budget_tokens`) into an OpenAI `/v1/chat/completions` JSON payload.
pub fn apply_basalt_thinking(body: &mut Value, thinking: ThinkingDepth) {
    match thinking {
        ThinkingDepth::Default => {}
        ThinkingDepth::Off => {
            body["reasoning_effort"] = json!("none");
            body["reasoning_budget_tokens"] = json!(0);
        }
        ThinkingDepth::Low => {
            body["reasoning_effort"] = json!("low");
            body["reasoning_budget_tokens"] = json!(512);
        }
        ThinkingDepth::Medium => {
            body["reasoning_effort"] = json!("medium");
            body["reasoning_budget_tokens"] = json!(2_048);
        }
        ThinkingDepth::High => {
            body["reasoning_effort"] = json!("high");
            body["reasoning_budget_tokens"] = json!(8_192);
        }
        ThinkingDepth::Max => {
            body["reasoning_effort"] = json!("high");
        }
    }
}

/// Best-effort NVIDIA total VRAM detection in bytes via `nvidia-smi`.
pub fn detect_nvidia_vram_bytes() -> Option<u64> {
    gestu_model_fit::hardware::gpu_memory()?
        .total
        .checked_mul(gestu_model_fit::MIB)
}

#[derive(Debug, Deserialize)]
struct OpenAiLocalChunkDto {
    #[serde(default)]
    choices: Vec<OpenAiLocalChoice>,
    #[serde(default)]
    usage: Option<OpenAiLocalUsage>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct OpenAiLocalChoice {
    #[serde(default)]
    delta: Option<OpenAiLocalDelta>,
}

#[derive(Debug, Deserialize)]
struct OpenAiLocalDelta {
    #[serde(default)]
    content: Option<Value>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<OpenAiLocalToolCall>>,
}

#[derive(Debug, Deserialize)]
struct OpenAiLocalToolCall {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<OpenAiLocalFunction>,
}

#[derive(Debug, Deserialize)]
struct OpenAiLocalFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct OpenAiLocalUsage {
    #[serde(default)]
    prompt_tokens: Option<i64>,
    #[serde(default)]
    completion_tokens: Option<i64>,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<i64>,
    #[serde(default)]
    prompt_cache_miss_tokens: Option<i64>,
    #[serde(default)]
    prompt_tokens_details: Option<OpenAiLocalPromptDetails>,
}

#[derive(Debug, Deserialize)]
struct OpenAiLocalPromptDetails {
    #[serde(default)]
    cached_tokens: Option<i64>,
}

fn local_content_to_string(v: Option<&Value>) -> String {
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

fn build_openai_wire_messages(
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    vision_enabled: bool,
) -> Vec<OpenAIMessage> {
    let prepped = with_current_time(&cap_for_request(messages, MAX_REQUEST_MESSAGE_CHARS), None);
    let converted: Vec<OpenAIMessage> = prepped
        .iter()
        .filter(|m| !m.pending)
        .map(|msg| {
            to_openai_message(
                msg,
                crate::catalog::ReasoningRequestMode::None,
                vision_enabled,
                false,
            )
        })
        .collect();
    let mut out = Vec::with_capacity(converted.len() + 1);
    if let Some(sp) = system_prompt
        && !sp.trim().is_empty()
    {
        out.push(OpenAIMessage {
            role: "system".to_string(),
            content: Some(Value::String(sp.to_string())),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        });
    }
    out.extend(sanitize_tool_messages(&converted, false));
    out
}

/// Streams a chat completion from any OpenAI-compatible loopback local server (Basalt/Adamant or
/// SafeTensors) with >= 300s TTFB timeout and 150s per-chunk idle timeout.
#[allow(clippy::too_many_arguments)]
pub async fn stream_openai_local_chat<F>(
    client: &Client,
    base_url: &str,
    model_name: &str,
    api_key: Option<&str>,
    vision_enabled: bool,
    max_output_tokens: u32,
    use_basalt_thinking: bool,
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    tools: &[ToolSchema],
    thinking: ThinkingDepth,
    request_timeout: Option<Duration>,
    cancel_rx: Option<&watch::Receiver<bool>>,
    mut on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    if is_cancelled(cancel_rx) {
        return Err(LlmError::Cancelled);
    }

    let wire_messages = build_openai_wire_messages(messages, system_prompt, vision_enabled);
    let mut body = json!({
        "model": model_name,
        "messages": wire_messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if max_output_tokens > 0 {
        body["max_tokens"] = Value::Number(max_output_tokens.into());
    }
    if use_basalt_thinking {
        apply_basalt_thinking(&mut body, thinking);
    } else {
        crate::local_llama::apply_local_thinking(&mut body, thinking);
    }
    if !tools.is_empty() {
        let tools_json: Vec<Value> = tools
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

    let endpoint = format!("{}/v1/chat/completions", base_url.trim_end_matches('/'));
    let mut http_req = client
        .post(&endpoint)
        .header("Accept", "text/event-stream")
        .json(&body);
    if let Some(key) = api_key
        && !key.trim().is_empty()
    {
        http_req = http_req.bearer_auth(key.trim());
    }

    let first_byte_timeout = effective_first_byte_timeout(true, request_timeout);
    let resp = tokio::select! {
        biased;
        _ = wait_for_cancelled(cancel_rx) => return Err(LlmError::Cancelled),
        res = send_with_first_byte_timeout(http_req, Some(first_byte_timeout)) => res?,
    };

    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let err_body = resp.text().await.unwrap_or_default();
        return Err(LlmError::from_status(code, err_body));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !content_type.contains("text/event-stream") {
        let raw = tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LlmError::Cancelled),
            res = resp.text() => res?,
        };
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| LlmError::Generic(format!("Invalid local OpenAI JSON response: {e}")))?;
        let msg = val
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"));
        let raw_text = local_content_to_string(msg.and_then(|m| m.get("content")));
        let mut reasoning_buf = msg
            .and_then(|m| m.get("reasoning_content").or_else(|| m.get("reasoning")))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_default();
        let mut text = String::new();
        let mut ex = crate::stream::ThinkTagExtractor::new();
        for ev in ex.push(&raw_text).into_iter().chain(ex.finish()) {
            match ev {
                StreamEvent::Text(t) => text.push_str(&t),
                StreamEvent::Reasoning(r) => reasoning_buf.push_str(&r),
                _ => {}
            }
        }
        let reasoning = (!reasoning_buf.is_empty()).then_some(reasoning_buf);
        if let Some(r) = &reasoning {
            on_event(StreamEvent::Reasoning(r.clone()));
        }
        if !text.is_empty() {
            on_event(StreamEvent::Text(text.clone()));
        }
        let mut calls_map: BTreeMap<usize, ToolCallRecord> = BTreeMap::new();
        if let Some(tcs) = msg
            .and_then(|m| m.get("tool_calls"))
            .and_then(|v| v.as_array())
        {
            for (idx, tc) in tcs.iter().enumerate() {
                let id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let arguments = match tc.get("function").and_then(|f| f.get("arguments")) {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => "{}".to_string(),
                };
                calls_map.insert(
                    idx,
                    ToolCallRecord {
                        id,
                        name,
                        arguments,
                        thought_signature: None,
                        responses_reasoning_items: None,
                    },
                );
            }
        }
        let usage = val
            .get("usage")
            .and_then(|u| serde_json::from_value::<OpenAiLocalUsage>(u.clone()).ok())
            .map(usage_from_local_dto)
            .unwrap_or_default();
        return Ok(StreamingChatResponse {
            text,
            reasoning,
            tool_calls: calls_map.into_values().collect(),
            usage,
            streamed: false,
            responses_id: None,
            updated_quota: None,
            timings: None,
        });
    }

    let mut accumulator = StreamAccumulator::new();
    let mut think_extractor = crate::stream::ThinkTagExtractor::new();
    let mut byte_stream = resp.bytes_stream();
    let mut buffer: Vec<u8> = Vec::with_capacity(4096);
    let mut decoder = SseDecoder::new();
    let mut saw_frame = false;
    let mut saw_done = false;
    let mut next_tool_index = 0usize;

    let mut handle_data = |data: &str| -> Result<(), LlmError> {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed == "[DONE]" {
            saw_done = true;
            return Ok(());
        }
        let chunk = match serde_json::from_str::<OpenAiLocalChunkDto>(trimmed) {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "dropped malformed local OpenAI SSE chunk");
                return Ok(());
            }
        };
        saw_frame = true;
        if let Some(err_val) = chunk.error {
            let msg = err_val
                .get("message")
                .and_then(|m| m.as_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| err_val.to_string());
            return Err(LlmError::Generic(msg));
        }
        if let Some(u) = chunk.usage {
            let parsed = usage_from_local_dto(u);
            let ev = StreamEvent::Usage {
                input_tokens: parsed.input_tokens,
                output_tokens: parsed.output_tokens,
                cache_hit_tokens: parsed.cache_hit_tokens,
                cache_miss_tokens: parsed.cache_miss_tokens,
            };
            accumulator.apply(&ev);
            on_event(ev);
        }
        if let Some(choice) = chunk.choices.into_iter().next()
            && let Some(delta) = choice.delta
        {
            if let Some(r) = delta
                .reasoning_content
                .or(delta.reasoning)
                .filter(|s| !s.is_empty())
            {
                let ev = StreamEvent::Reasoning(r);
                accumulator.apply(&ev);
                on_event(ev);
            }
            let text = local_content_to_string(delta.content.as_ref());
            if !text.is_empty() {
                for ev in think_extractor.push(&text) {
                    accumulator.apply(&ev);
                    on_event(ev);
                }
            }
            if let Some(calls) = delta.tool_calls {
                for tc in calls {
                    let index = tc.index.unwrap_or_else(|| {
                        let i = next_tool_index;
                        next_tool_index += 1;
                        i
                    });
                    if index >= next_tool_index {
                        next_tool_index = index + 1;
                    }
                    let args_delta = tc.function.as_ref().and_then(|f| {
                        f.arguments.as_ref().and_then(|v| match v {
                            Value::String(s) => Some(s.clone()),
                            Value::Null => None,
                            other => Some(other.to_string()),
                        })
                    });
                    let ev = StreamEvent::ToolCallDelta {
                        index,
                        id: tc.id,
                        name: tc.function.as_ref().and_then(|f| f.name.clone()),
                        arguments_delta: args_delta,
                        thought_signature: None,
                        responses_reasoning_items: None,
                    };
                    accumulator.apply(&ev);
                    on_event(ev);
                }
            }
        }
        Ok(())
    };

    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LlmError::Cancelled),
            res = tokio::time::timeout(DEFAULT_SSE_CHUNK_IDLE_TIMEOUT, byte_stream.next()) => {
                match res {
                    Ok(item) => item,
                    Err(_) => {
                        return Err(LlmError::Connection(format!(
                            "Local stream stalled: no data received for {}s",
                            DEFAULT_SSE_CHUNK_IDLE_TIMEOUT.as_secs()
                        )));
                    }
                }
            }
        };
        let Some(chunk_res) = next_chunk else {
            break;
        };
        let chunk = chunk_res?;
        buffer.extend_from_slice(&chunk);
        let mut consumed = 0usize;
        while let Some(rel_nl) = buffer[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let line = String::from_utf8_lossy(&buffer[consumed..line_end]);
            consumed = line_end + 1;
            if let Some(ev) = decoder.feed(&line) {
                handle_data(&ev.data)?;
            }
        }
        if consumed > 0 {
            buffer.drain(..consumed);
        }
    }
    if !buffer.is_empty() {
        let tail = String::from_utf8_lossy(&buffer);
        if let Some(ev) = decoder.feed(&tail) {
            handle_data(&ev.data)?;
        }
    }
    if let Some(ev) = decoder.flush() {
        handle_data(&ev.data)?;
    }
    for tail_ev in think_extractor.finish() {
        accumulator.apply(&tail_ev);
        on_event(tail_ev);
    }

    if !saw_frame && !saw_done && accumulator.is_empty() {
        return Err(LlmError::Connection(
            "Local OpenAI server stream produced no frames".to_string(),
        ));
    }

    Ok(accumulator.finish(true, None, None))
}

fn usage_from_local_dto(u: OpenAiLocalUsage) -> TokenUsage {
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
}

#[cfg(windows)]
fn kill_process_tree_windows(pid: u32) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

async fn terminate_managed_child(
    mut child: Child,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let _ = tokio::task::spawn_blocking(move || kill_process_tree_windows(pid)).await;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(DEFAULT_ENGINE_SHUTDOWN_WAIT, child.wait()).await;
    for task in [stdout_task, stderr_task].into_iter().flatten() {
        let mut handle = task;
        if tokio::time::timeout(Duration::from_millis(500), &mut handle)
            .await
            .is_err()
        {
            handle.abort();
        }
    }
}

fn drain_lines_to_debug<R>(
    reader: R,
    target_name: &'static str,
    tail: Arc<std::sync::Mutex<Vec<String>>>,
) -> JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                debug!(target = target_name, "{trimmed}");
                let mut guard = lock_recover(&tail);
                if guard.len() >= 40 {
                    guard.remove(0);
                }
                guard.push(trimmed.to_string());
            }
        }
    })
}

// -----------------------------------------------------------------------------
// LocalBasaltEngine (Basalt / Adamant `.basalt` loopback OpenAI server)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BasaltLaunchConfig {
    #[serde(default)]
    pub basalt_exe_path: String,
    #[serde(default)]
    pub python_exe_path: String,
    #[serde(default)]
    pub gpu_indices: String,
    /// Requested context window (`0` = Auto: defaults to 16,384 + FP8 KV on Inkling packs).
    #[serde(default)]
    pub context_tokens: u32,
    /// Requested KV cache dtype (`""` = Auto, `"fp8"`, `"fp16"`).
    #[serde(default)]
    pub kv_cache_mode: String,
    #[serde(default)]
    pub max_output_tokens: u32,
    #[serde(default = "default_idle_minutes")]
    pub idle_unload_minutes: u32,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

fn default_idle_minutes() -> u32 {
    DEFAULT_IDLE_UNLOAD_MINUTES
}

impl Default for BasaltLaunchConfig {
    fn default() -> Self {
        Self {
            basalt_exe_path: String::new(),
            python_exe_path: String::new(),
            gpu_indices: String::new(),
            context_tokens: 0,
            kv_cache_mode: String::new(),
            max_output_tokens: 0,
            idle_unload_minutes: DEFAULT_IDLE_UNLOAD_MINUTES,
            extra_args: Vec::new(),
        }
    }
}

fn basalt_exe_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["basalt.exe", "basalt"]
    }
    #[cfg(not(windows))]
    {
        &["basalt"]
    }
}

fn probe_dir_for_basalt(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let subdirs = [
        dir.to_path_buf(),
        dir.join("bin"),
        dir.join("adamant").join("bin"),
        dir.join("basalt").join("bin"),
    ];
    for sub in subdirs {
        for name in basalt_exe_names() {
            let cand = sub.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Auto-discovers `basalt.exe` in priority order:
/// 1. Configured `basalt_exe_path` (file or directory)
/// 2. `GESTU_BASALT_EXE` environment override
/// 3. Caller-supplied `extra_dirs`
/// 4. App executable directory & current working directory (and sibling `adamant/bin`)
/// 5. System `PATH`
pub fn find_basalt_executable(
    configured_path: Option<&str>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(cfg) = configured_path {
        let trimmed = cfg.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
            if let Some(found) = probe_dir_for_basalt(&p) {
                return Some(found);
            }
        }
    }

    if let Ok(env_path) = std::env::var("GESTU_BASALT_EXE") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
            if let Some(found) = probe_dir_for_basalt(&p) {
                return Some(found);
            }
        }
    }

    for dir in extra_dirs {
        if let Some(found) = probe_dir_for_basalt(dir) {
            return Some(found);
        }
    }

    let mut local_dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        local_dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            local_dirs.push(grand.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        local_dirs.push(cwd.clone());
        if let Some(parent) = cwd.parent() {
            local_dirs.push(parent.to_path_buf());
        }
    }
    for dir in local_dirs {
        if let Some(found) = probe_dir_for_basalt(&dir) {
            return Some(found);
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for name in basalt_exe_names() {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    None
}

/// Validates a `.venv` by checking that its `pyvenv.cfg` `home = ...` directory still exists on disk.
fn venv_python_is_valid(venv_dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let py = venv_dir.join("Scripts").join("python.exe");
    #[cfg(not(windows))]
    let py = venv_dir.join("bin").join("python");

    if !py.is_file() {
        return None;
    }
    let cfg_path = venv_dir.join("pyvenv.cfg");
    if let Ok(cfg) = std::fs::read_to_string(&cfg_path) {
        for line in cfg.lines() {
            if let Some((k, v)) = line.split_once('=')
                && k.trim().eq_ignore_ascii_case("home")
            {
                let home = PathBuf::from(v.trim());
                if !home.is_dir() {
                    return None;
                }
            }
        }
    }
    Some(py)
}

/// Returns `true` when `path` is Microsoft's 0-byte Windows Store Python app-execution alias
/// (`...\Microsoft\WindowsApps\python*.exe`) which fails with "Python was not found" when spawned.
pub fn is_windows_store_python_stub(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let lower = path.to_string_lossy().to_ascii_lowercase();
        if lower.contains(r"\microsoft\windowsapps\") {
            return true;
        }
        if let Ok(meta) = std::fs::metadata(path)
            && meta.len() == 0
        {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    false
}

/// Discovers CUDA runtime DLL directories (notably CUDA 13 `cudart64_13.dll` required by
/// Adamant/Basalt binaries) so spawned local engines never abort with `STATUS_DLL_NOT_FOUND`.
pub fn discover_cuda_runtime_bin_dirs(extra_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_if_dir = |p: PathBuf| {
        if p.is_dir() && !dirs.iter().any(|d: &PathBuf| d == &p) {
            dirs.push(p);
        }
    };

    for root in extra_roots {
        push_if_dir(root.clone());
        push_if_dir(root.join("bin").join("x64"));
        push_if_dir(root.join("bin"));
    }

    for env_key in [
        "GESTU_CUDA_BIN",
        "CUDA_PATH",
        "CUDA_PATH_V13_0",
        "CUDA_PATH_V12_8",
    ] {
        if let Ok(val) = std::env::var(env_key) {
            let p = PathBuf::from(val.trim());
            push_if_dir(p.join("bin").join("x64"));
            push_if_dir(p.join("bin"));
            push_if_dir(p);
        }
    }

    #[cfg(windows)]
    {
        let known_roots = [r"C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA"];
        for known in known_roots {
            let root = PathBuf::from(known);
            push_if_dir(root.join("bin").join("x64"));
            push_if_dir(root.join("bin"));
            if let Ok(entries) = std::fs::read_dir(&root) {
                let mut subs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                subs.sort();
                subs.reverse(); // Prefer newest version (e.g. v13.x before v12.x)
                for sub in subs {
                    push_if_dir(sub.join("bin").join("x64"));
                    push_if_dir(sub.join("bin"));
                }
            }
        }
    }

    dirs
}

/// Builds a `PATH` environment value with `prefix_dirs` prepended ahead of the current `PATH`.
pub fn prepend_dirs_to_path_env(prefix_dirs: &[PathBuf]) -> std::ffi::OsString {
    let mut all: Vec<PathBuf> = prefix_dirs.to_vec();
    if let Some(existing) = std::env::var_os("PATH") {
        all.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(all).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}

/// Locates `uv` / `uv.exe` for isolated ephemeral Python environments (e.g. Adamant `serve.server`).
pub fn find_uv_executable() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["uv.exe", "uv"]
    } else {
        &["uv"]
    };

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for name in names {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let py_root = PathBuf::from(&appdata).join("Python");
            if let Ok(entries) = std::fs::read_dir(&py_root) {
                let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                dirs.sort();
                dirs.reverse();
                for d in dirs {
                    let cand = d.join("Scripts").join("uv.exe");
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            for rel in [r".local\bin\uv.exe", r".cargo\bin\uv.exe"] {
                let cand = PathBuf::from(&profile).join(rel);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    None
}

/// Resolves a working Python interpreter for `basalt.exe serve` (`serve.server`), skipping
/// Microsoft Store 0-byte `WindowsApps\python.exe` stubs.
pub fn resolve_basalt_python(
    install_root: &Path,
    configured_python: Option<&str>,
) -> Option<PathBuf> {
    if let Some(cfg) = configured_python {
        let trimmed = cfg.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() && !is_windows_store_python_stub(&p) {
                return Some(p);
            }
        }
    }
    if let Some(valid_venv_py) = venv_python_is_valid(&install_root.join(".venv")) {
        return Some(valid_venv_py);
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        let names: &[&str] = if cfg!(windows) {
            &["python.exe", "python3.exe"]
        } else {
            &["python3", "python"]
        };
        for dir in std::env::split_paths(&path_os) {
            for name in names {
                let cand = dir.join(name);
                if cand.is_file() && !is_windows_store_python_stub(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let uv_py_dir = PathBuf::from(&appdata).join("uv").join("python");
            if let Ok(entries) = std::fs::read_dir(&uv_py_dir) {
                let mut dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                dirs.sort();
                dirs.reverse();
                for d in dirs {
                    let cand = d.join("python.exe");
                    if cand.is_file() && !is_windows_store_python_stub(&cand) {
                        return Some(cand);
                    }
                }
            }
        }
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let py_dir = PathBuf::from(&local_app).join("Programs").join("Python");
            if let Ok(entries) = std::fs::read_dir(&py_dir) {
                let mut dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                dirs.sort();
                dirs.reverse();
                for d in dirs {
                    let cand = d.join("python.exe");
                    if cand.is_file() && !is_windows_store_python_stub(&cand) {
                        return Some(cand);
                    }
                }
            }
        }
    }
    None
}

fn basalt_extra_has_flag(extra_args: &[String], flag: &str) -> bool {
    let prefix = format!("{flag}=");
    extra_args.iter().any(|arg| {
        let lower = arg.trim().to_ascii_lowercase();
        lower == flag || lower.starts_with(&prefix)
    })
}

fn append_basalt_context_and_kv_flags(
    args: &mut Vec<String>,
    model_path: &Path,
    cfg: &BasaltLaunchConfig,
) {
    let is_inkling = model_path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().contains("inkling"));

    if !basalt_extra_has_flag(&cfg.extra_args, "--max-context") {
        if cfg.context_tokens > 0 {
            args.push("--max-context".to_string());
            args.push(cfg.context_tokens.to_string());
        } else if is_inkling {
            // Inkling-2 defaults to 8K FP16 KV; 16K FP8 KV uses the same VRAM while doubling
            // context headroom for tool-calling agents and boosting hot GPU expert hit rate.
            args.push("--max-context".to_string());
            args.push("16384".to_string());
        }
    }

    if !basalt_extra_has_flag(&cfg.extra_args, "--kv") {
        let requested = cfg.kv_cache_mode.trim().to_ascii_lowercase();
        let resolved_kv: Option<&str> = if is_inkling {
            match requested.as_str() {
                "fp16" | "f16" => Some("fp16"),
                "fp8" | "q8_0" | "q4_0" => Some("fp8"),
                "" if cfg.context_tokens == 0 || cfg.context_tokens >= 16_384 => Some("fp8"),
                _ => None,
            }
        } else if !requested.is_empty() {
            match requested.as_str() {
                "fp16" | "f16" => Some("fp16"),
                "int8" | "q4_0" | "k8v4" => Some(match requested.as_str() {
                    "int8" => "int8",
                    "q4_0" => "q4_0",
                    _ => "k8v4",
                }),
                _ => None,
            }
        } else {
            None
        };
        if let Some(kv) = resolved_kv {
            args.push("--kv".to_string());
            args.push(kv.to_string());
        }
    }
}

/// Constructs the exact command `(program, args, work_dir)` to serve a `.basalt` pack via
/// Adamant/Basalt's OpenAI-compatible HTTP server (`basalt.exe serve --model <file.basalt> ...`
/// when a valid `.venv` or configured Python is available, or `uv run --with-requirements ...
/// python -m serve.server --engine-bin <basalt.exe>` when `.venv` is missing/broken).
pub fn build_basalt_serve_command(
    basalt_exe: &Path,
    model_path: &Path,
    port: u16,
    api_key: Option<&str>,
    cfg: &BasaltLaunchConfig,
) -> (PathBuf, Vec<String>, Option<PathBuf>) {
    let clean_model = crate::local_llama::strip_windows_verbatim_prefix(model_path);
    let clean_exe = crate::local_llama::strip_windows_verbatim_prefix(basalt_exe);
    let install_root = clean_exe
        .parent()
        .and_then(|bin| {
            let up = bin.parent()?;
            if up.join("serve").join("server.py").is_file() {
                Some(up.to_path_buf())
            } else {
                None
            }
        })
        .or_else(|| clean_exe.parent().map(Path::to_path_buf));

    let configured_py =
        (!cfg.python_exe_path.trim().is_empty()).then_some(cfg.python_exe_path.as_str());
    let has_valid_venv = install_root
        .as_deref()
        .and_then(|root| venv_python_is_valid(&root.join(".venv")))
        .is_some();

    // If the Adamant source tree has serve/server.py + requirements.txt but its `.venv` is missing
    // or points to a removed Python install, launch via `uv run --with-requirements` so all
    // lightweight server deps (numpy, jinja2, pillow, pyyaml, etc.) resolve automatically.
    if configured_py.is_none()
        && !has_valid_venv
        && let Some(root) = &install_root
        && root.join("serve").join("server.py").is_file()
        && root.join("requirements.txt").is_file()
        && let Some(uv_exe) = find_uv_executable()
    {
        let mut args = vec![
            "run".to_string(),
            "--no-project".to_string(),
            "--python".to_string(),
            "3.12".to_string(),
            "--with-requirements".to_string(),
            root.join("requirements.txt").to_string_lossy().into_owned(),
            "python".to_string(),
            "-m".to_string(),
            "serve.server".to_string(),
            "--model".to_string(),
            clean_model.to_string_lossy().into_owned(),
            "--engine-bin".to_string(),
            clean_exe.to_string_lossy().into_owned(),
            "--host".to_string(),
            LOOPBACK_HOST.to_string(),
            "--port".to_string(),
            port.to_string(),
        ];
        if !cfg.gpu_indices.trim().is_empty() {
            args.push("--gpu".to_string());
            args.push(cfg.gpu_indices.trim().to_string());
        }
        if let Some(key) = api_key
            && !key.trim().is_empty()
        {
            args.push("--api-key".to_string());
            args.push(key.trim().to_string());
        }
        append_basalt_context_and_kv_flags(&mut args, &clean_model, cfg);
        args.extend(
            cfg.extra_args
                .iter()
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty()),
        );
        return (uv_exe, args, Some(root.clone()));
    }

    let mut args = vec![
        "serve".to_string(),
        "--model".to_string(),
        clean_model.to_string_lossy().into_owned(),
        "--host".to_string(),
        LOOPBACK_HOST.to_string(),
        "--port".to_string(),
        port.to_string(),
    ];

    if let Some(root) = &install_root
        && let Some(py) = resolve_basalt_python(root, configured_py)
    {
        args.push("--python".to_string());
        args.push(py.to_string_lossy().into_owned());
    }

    if !cfg.gpu_indices.trim().is_empty() {
        args.push("--gpu".to_string());
        args.push(cfg.gpu_indices.trim().to_string());
    }

    if let Some(key) = api_key
        && !key.trim().is_empty()
    {
        args.push("--api-key".to_string());
        args.push(key.trim().to_string());
    }

    append_basalt_context_and_kv_flags(&mut args, &clean_model, cfg);

    args.extend(
        cfg.extra_args
            .iter()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty()),
    );

    (clean_exe, args, install_root)
}

#[derive(Default)]
struct ManagedExternalChild {
    monitor: Option<Arc<Monitor>>,
    child: Option<Child>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    base_url: Option<String>,
    api_key: Option<String>,
    model_name: Option<String>,
    active_model_path: Option<PathBuf>,
    active_context_tokens: u32,
    active_kv_cache_mode: String,
    vision_enabled: bool,
    context_window_tokens: u32,
}

impl ManagedExternalChild {
    async fn shutdown(&mut self) {
        let mut old = std::mem::take(self);
        if let Some(child) = old.child.take() {
            terminate_managed_child(child, old.stdout_task.take(), old.stderr_task.take()).await;
        }
    }

    async fn memory_tick(
        lifecycle: &AsyncMutex<Self>,
        status: &StdRwLock<LocalEngineStatusSnapshot>,
        events: &MemoryEvents,
        monitor: Arc<Monitor>,
        sample: gestu_model_fit::pressure::Reading,
    ) {
        let Ok(mut state) = lifecycle.try_lock() else {
            return;
        };
        if state.child.is_none() || !monitor.current(&state.monitor) {
            return;
        }
        if state
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
        {
            state.shutdown().await;
            *write_recover(status) = LocalEngineStatusSnapshot {
                state: LocalEngineState::Error,
                last_error: Some("Local runner exited.".into()),
                ..Default::default()
            };
            drop(state);
            events.notify(None);
            return;
        }
        let reason = monitor.evaluate(sample, status);
        if let Some(message) = &reason {
            warn!("{message}");
            state.shutdown().await;
            *write_recover(status) = LocalEngineStatusSnapshot {
                memory_status: Some(message.clone()),
                ..Default::default()
            };
        }
        drop(state);
        events.notify(reason);
    }

    fn is_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn kill_sync_on_drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            #[cfg(windows)]
            if let Some(pid) = c.id() {
                kill_process_tree_windows(pid);
            }
            let _ = c.start_kill();
        }
        if let Some(t) = self.stdout_task.take() {
            t.abort();
        }
        if let Some(t) = self.stderr_task.take() {
            t.abort();
        }
        self.base_url = None;
    }
}

fn record_load_error(
    status: &StdRwLock<LocalEngineStatusSnapshot>,
    events: &MemoryEvents,
    err: &LocalLlamaError,
) {
    if let LocalLlamaError::MemoryPressure(reason) = err {
        *write_recover(status) = LocalEngineStatusSnapshot {
            state: LocalEngineState::Error,
            last_error: Some(reason.clone()),
            ..Default::default()
        };
        events.notify(Some(reason.clone()));
    } else {
        *write_recover(status) = LocalEngineStatusSnapshot::default();
    }
}

struct LocalBasaltInner {
    client: Client,
    config: StdRwLock<BasaltLaunchConfig>,
    on_child_spawned: StdRwLock<Option<ChildPidCallback>>,
    extra_search_dirs: StdRwLock<Vec<PathBuf>>,
    base_start_port: AtomicUsize,
    health_timeout_ms: AtomicI64,
    lifecycle: AsyncMutex<ManagedExternalChild>,
    memory_events: MemoryEvents,
    status: StdRwLock<LocalEngineStatusSnapshot>,
}

impl Drop for LocalBasaltInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.lifecycle.try_lock() {
            guard.kill_sync_on_drop();
        }
    }
}

/// Managed loopback OpenAI-compatible inference engine for `.basalt` packs (Adamant / Basalt).
#[derive(Clone)]
pub struct LocalBasaltEngine {
    inner: Arc<LocalBasaltInner>,
}

impl LocalBasaltEngine {
    pub fn new(client: Client, config: BasaltLaunchConfig) -> Self {
        Self {
            inner: Arc::new(LocalBasaltInner {
                client,
                config: StdRwLock::new(config),
                on_child_spawned: StdRwLock::new(None),
                extra_search_dirs: StdRwLock::new(Vec::new()),
                base_start_port: AtomicUsize::new(DEFAULT_BASALT_PORT as usize),
                health_timeout_ms: AtomicI64::new(DEFAULT_ENGINE_HEALTH_TIMEOUT.as_millis() as i64),
                lifecycle: AsyncMutex::new(ManagedExternalChild::default()),
                memory_events: MemoryEvents::default(),
                status: StdRwLock::new(LocalEngineStatusSnapshot::default()),
            }),
        }
    }

    pub fn set_child_pid_callback(&self, cb: Option<ChildPidCallback>) {
        *write_recover(&self.inner.on_child_spawned) = cb;
    }

    pub(crate) fn set_memory_callback(&self, cb: Arc<dyn Fn(Option<String>) + Send + Sync>) {
        self.inner.memory_events.set(cb);
    }

    pub fn config(&self) -> BasaltLaunchConfig {
        read_recover(&self.inner.config).clone()
    }

    pub fn update_config(&self, config: BasaltLaunchConfig) {
        *write_recover(&self.inner.config) = config;
    }

    pub fn set_basalt_exe_path(&self, path: String) {
        write_recover(&self.inner.config).basalt_exe_path = path.trim().to_string();
    }

    pub fn set_launch_overrides(&self, context_tokens: u32, kv_cache_mode: String) {
        let mut cfg = write_recover(&self.inner.config);
        cfg.context_tokens = context_tokens;
        cfg.kv_cache_mode = kv_cache_mode;
    }

    pub fn with_extra_search_dirs(self, dirs: Vec<PathBuf>) -> Self {
        *write_recover(&self.inner.extra_search_dirs) = dirs;
        self
    }

    pub fn status_snapshot(&self) -> LocalEngineStatusSnapshot {
        read_recover(&self.inner.status).clone()
    }

    pub async fn shutdown(&self) {
        let mut st = self.inner.lifecycle.lock().await;
        st.shutdown().await;
        *write_recover(&self.inner.status) = LocalEngineStatusSnapshot::default();
    }

    /// Starts (or reuses) a loopback `basalt.exe serve` process for `model_path`.
    pub async fn ensure_started(
        &self,
        model_path: &Path,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<LocalEngineStatusSnapshot, LocalLlamaError> {
        if is_cancelled(cancel_rx) {
            return Err(LocalLlamaError::Cancelled);
        }
        if !model_path.is_file() {
            return Err(LocalLlamaError::ModelNotFound(
                model_path.display().to_string(),
            ));
        }

        let canonical = crate::local_llama::strip_windows_verbatim_prefix(
            &std::fs::canonicalize(model_path).unwrap_or_else(|_| model_path.to_path_buf()),
        );
        let cfg = self.config();
        let mut st = self.inner.lifecycle.lock().await;

        if st.active_model_path.as_ref() == Some(&canonical)
            && st.active_context_tokens == cfg.context_tokens
            && st.active_kv_cache_mode == cfg.kv_cache_mode
            && st.is_alive()
            && st.base_url.is_some()
        {
            return Ok(self.status_snapshot());
        }

        st.shutdown().await;
        {
            let mut snap = write_recover(&self.inner.status);
            *snap = LocalEngineStatusSnapshot::default();
            snap.state = LocalEngineState::Initializing;
            snap.active_model_path = Some(canonical.clone());
            snap.last_error = None;
        }

        let extra_dirs = read_recover(&self.inner.extra_search_dirs).clone();
        let basalt_exe = find_basalt_executable(
            (!cfg.basalt_exe_path.trim().is_empty()).then_some(cfg.basalt_exe_path.as_str()),
            &extra_dirs,
        )
        .ok_or_else(|| {
            let msg = "Choose the installed basalt.exe in Settings → Local AI, or add it to PATH."
                .to_string();
            let mut snap = write_recover(&self.inner.status);
            snap.state = LocalEngineState::Error;
            snap.last_error = Some(msg.clone());
            LocalLlamaError::ServerStartFailed(msg)
        })?;

        let _start = crate::model_fit::START.lock().await;
        let (_, _, fit_note) =
            crate::model_fit::inspect_runner_advisory(canonical.clone(), None).await;
        if let Some(note) = fit_note {
            info!(%note, "basalt launch memory advisory");
        }
        if is_cancelled(cancel_rx) {
            write_recover(&self.inner.status).state = LocalEngineState::Uninitialized;
            return Err(LocalLlamaError::Cancelled);
        }
        let start_port = self.inner.base_start_port.load(Ordering::SeqCst) as u16;
        let port = find_free_loopback_port(start_port).ok_or_else(|| {
            LocalLlamaError::ServerStartFailed(format!(
                "No free loopback port available starting at {start_port}"
            ))
        })?;
        let base_url = format!("http://{LOOPBACK_HOST}:{port}");
        let api_key = generate_loopback_api_key();

        let (program, args, work_dir) =
            build_basalt_serve_command(&basalt_exe, &canonical, port, Some(&api_key), &cfg);
        let redacted = crate::local_llama::redact_launch_args(&args);

        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let cuda_dirs = discover_cuda_runtime_bin_dirs(&extra_dirs);
        if !cuda_dirs.is_empty() {
            cmd.env("PATH", prepend_dirs_to_path_env(&cuda_dirs));
        }
        if let Some(dir) = work_dir {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            let msg = format!("Failed to spawn {}: {e}", program.display());
            let mut snap = write_recover(&self.inner.status);
            snap.state = LocalEngineState::Error;
            snap.last_error = Some(msg.clone());
            LocalLlamaError::ServerStartFailed(msg)
        })?;

        if let Some(pid) = child.id()
            && let Some(cb) = read_recover(&self.inner.on_child_spawned).as_ref()
        {
            cb(pid);
        }

        let tail = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let stdout_task = child
            .stdout
            .take()
            .map(|r| drain_lines_to_debug(r, "basalt_server", tail.clone()));
        let stderr_task = child
            .stderr
            .take()
            .map(|r| drain_lines_to_debug(r, "basalt_server", tail.clone()));

        let timeout =
            Duration::from_millis(self.inner.health_timeout_ms.load(Ordering::SeqCst) as u64);
        let health = wait_for_basalt_healthy(
            &self.inner.client,
            &mut child,
            &base_url,
            Some(&api_key),
            timeout,
            cancel_rx,
        )
        .await;

        match health {
            Ok(Some((model_name, vision, max_ctx))) => {
                info!(url = %base_url, model = %model_name, "local Basalt server ready");
                let stem = canonical
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("basalt")
                    .to_string();
                let resolved_name = if model_name.is_empty() {
                    stem.clone()
                } else {
                    model_name
                };
                st.child = Some(child);
                st.monitor = Some(Monitor::spawn(
                    &self.inner,
                    true,
                    |inner, session, sample| async move {
                        ManagedExternalChild::memory_tick(
                            &inner.lifecycle,
                            &inner.status,
                            &inner.memory_events,
                            session,
                            sample,
                        )
                        .await;
                    },
                ));
                st.stdout_task = stdout_task;
                st.stderr_task = stderr_task;
                st.base_url = Some(base_url.clone());
                st.api_key = Some(api_key);
                st.model_name = Some(resolved_name.clone());
                st.active_model_path = Some(canonical.clone());
                st.active_context_tokens = cfg.context_tokens;
                st.active_kv_cache_mode = cfg.kv_cache_mode.clone();
                st.vision_enabled = vision;
                st.context_window_tokens = max_ctx;

                let mut snap = write_recover(&self.inner.status);
                snap.state = LocalEngineState::Ready;
                snap.active_model_id = Some(resolved_name);
                snap.active_model_path = Some(canonical);
                snap.active_server_url = Some(base_url);
                snap.active_backend = Some(HardwareBackend::Gpu);
                snap.is_managed_process = true;
                snap.vision_enabled = vision;
                snap.context_window_tokens = max_ctx;
                snap.last_launch_args_redacted = redacted;
                snap.last_error = None;
                Ok(snap.clone())
            }
            Ok(None) => {
                let exit = child.try_wait().ok().flatten();
                terminate_managed_child(child, stdout_task, stderr_task).await;
                let logs_tail = lock_recover(&tail).join(" | ");
                let msg = format_basalt_startup_error(exit, port, &logs_tail);
                let mut snap = write_recover(&self.inner.status);
                snap.state = LocalEngineState::Error;
                snap.last_error = Some(msg.clone());
                Err(LocalLlamaError::ServerStartFailed(msg))
            }
            Err(err) => {
                terminate_managed_child(child, stdout_task, stderr_task).await;
                record_load_error(&self.inner.status, &self.inner.memory_events, &err);
                Err(err)
            }
        }
    }

    pub async fn stream_chat<F>(
        &self,
        model_path: &Path,
        req: StreamRequest<'_>,
        cancel_rx: Option<&watch::Receiver<bool>>,
        on_event: F,
    ) -> Result<StreamingChatResponse, LlmError>
    where
        F: FnMut(StreamEvent) + Send,
    {
        self.ensure_started(model_path, cancel_rx).await?;
        let (base_url, api_key, model_name, vision, lease) = {
            let st = self.inner.lifecycle.lock().await;
            (
                st.base_url
                    .clone()
                    .ok_or_else(|| LlmError::Generic("Basalt server is not running".into()))?,
                st.api_key.clone(),
                st.model_name
                    .clone()
                    .unwrap_or_else(|| "basalt".to_string()),
                st.vision_enabled,
                st.monitor.as_ref().map(|m| m.subscribe()),
            )
        };
        let cfg = self.config();
        let stream = stream_openai_local_chat(
            &self.inner.client,
            &base_url,
            &model_name,
            api_key.as_deref(),
            vision,
            cfg.max_output_tokens,
            true,
            req.messages,
            req.system_prompt,
            req.tools,
            ThinkingDepth::from_wire(&req.credentials.thinking_effort),
            req.request_timeout,
            cancel_rx,
            on_event,
        );
        runtime_memory::protect(lease, stream).await
    }
}

fn format_basalt_startup_error(
    exit: Option<std::process::ExitStatus>,
    port: u16,
    logs_tail: &str,
) -> String {
    let lower = logs_tail.to_ascii_lowercase();
    if lower.contains("sm_120")
        || lower.contains("compute capability")
        || lower.contains("blackwell")
    {
        return format!(
            "Basalt binary rejected this GPU architecture ({logs_tail}). Choose a Basalt build compatible with your GPU in Settings → Local AI."
        );
    }
    if lower.contains("modulenotfounderror") || lower.contains("no module named") {
        return format!(
            "Basalt Python server dependencies are missing ({logs_tail}). Install adamant/requirements.txt in the Adamant .venv (numpy, jinja2, markupsafe, regex, pyyaml, tqdm, pillow, psutil)."
        );
    }
    match exit {
        Some(code) if !logs_tail.is_empty() => {
            format!("basalt serve exited ({code}) on port {port}: {logs_tail}")
        }
        Some(code) => format!("basalt serve exited ({code}) on port {port}"),
        None if !logs_tail.is_empty() => {
            format!("basalt serve timed out becoming ready on port {port}: {logs_tail}")
        }
        None => format!("basalt serve timed out becoming ready on port {port}"),
    }
}

async fn wait_for_basalt_healthy(
    client: &Client,
    child: &mut Child,
    base_url: &str,
    api_key: Option<&str>,
    timeout: Duration,
    cancel_rx: Option<&watch::Receiver<bool>>,
) -> Result<Option<(String, bool, u32)>, LocalLlamaError> {
    let deadline = Instant::now() + timeout;
    loop {
        if is_cancelled(cancel_rx) {
            return Err(LocalLlamaError::Cancelled);
        }
        if matches!(child.try_wait(), Ok(Some(_))) {
            return Ok(None);
        }

        let mut req = client
            .get(format!("{base_url}/health"))
            .timeout(DEFAULT_ENGINE_PROBE_TIMEOUT);
        if let Some(key) = api_key {
            req = req.bearer_auth(key);
        }
        if let Ok(resp) = req.send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<Value>().await
        {
            let loaded = val.get("loaded").and_then(|v| v.as_bool()).unwrap_or(true);
            let loading = val
                .get("loading")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if loaded && !loading {
                let model = val
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let images = val.get("images").and_then(|v| v.as_bool()).unwrap_or(false);
                let max_ctx = val
                    .get("max_context")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(32_768) as u32;
                return Ok(Some((model, images, max_ctx)));
            }
        }

        if Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LocalLlamaError::Cancelled),
            _ = tokio::time::sleep(DEFAULT_ENGINE_HEALTH_POLL) => {}
        }
    }
}

// -----------------------------------------------------------------------------
// LocalSafeTensorsEngine (HuggingFace SafeTensors loopback OpenAI server)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafeTensorsRuntime {
    CustomCommand(String),
    MistralRs(PathBuf),
    Vllm(PathBuf),
    Sglang(PathBuf),
    Transformers(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SafeTensorsLaunchConfig {
    /// User-configured SafeTensors server binary path or command template
    /// (supports `{model}`, `{port}`, `{host}` placeholders).
    #[serde(default)]
    pub runtime_cmd: String,
    #[serde(default)]
    pub vram_budget_mb: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: u32,
    #[serde(default = "default_idle_minutes")]
    pub idle_unload_minutes: u32,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

impl Default for SafeTensorsLaunchConfig {
    fn default() -> Self {
        Self {
            runtime_cmd: String::new(),
            vram_budget_mb: None,
            max_output_tokens: 0,
            idle_unload_minutes: DEFAULT_IDLE_UNLOAD_MINUTES,
            extra_args: Vec::new(),
        }
    }
}

fn find_exe_in_dirs_or_path(names: &[&str], extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    let mut dirs = extra_dirs.to_vec();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        dirs.push(parent.to_path_buf());
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA")
        && !local_app_data.trim().is_empty()
    {
        let base = PathBuf::from(local_app_data);
        dirs.push(base.join("Gestu"));
        dirs.push(base.join("Gestu Data"));
        dirs.push(base.join("Gestu Data").join("bin"));
    }
    for dir in dirs {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for name in names {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

/// Auto-discovers a SafeTensors runtime in priority order:
/// 1. User-configured `safetensors_runtime_cmd`
/// 2. `mistralrs-server.exe` (app dir / `%LOCALAPPDATA%\Gestu` / `PATH`)
/// 3. `vllm` / `sglang` / `transformers` on `PATH`
pub fn discover_safetensors_runtime(
    configured_cmd: Option<&str>,
    extra_dirs: &[PathBuf],
) -> Option<SafeTensorsRuntime> {
    if let Some(cmd) = configured_cmd {
        let trimmed = cmd.trim();
        if !trimmed.is_empty() {
            return Some(SafeTensorsRuntime::CustomCommand(trimmed.to_string()));
        }
    }
    if let Ok(env_cmd) = std::env::var("GESTU_SAFETENSORS_CMD") {
        let trimmed = env_cmd.trim();
        if !trimmed.is_empty() {
            return Some(SafeTensorsRuntime::CustomCommand(trimmed.to_string()));
        }
    }

    let mistral_names: &[&str] = if cfg!(windows) {
        &["mistralrs-server.exe", "mistralrs-server"]
    } else {
        &["mistralrs-server"]
    };
    if let Some(exe) = find_exe_in_dirs_or_path(mistral_names, extra_dirs) {
        return Some(SafeTensorsRuntime::MistralRs(exe));
    }

    let vllm_names: &[&str] = if cfg!(windows) {
        &["vllm.exe", "vllm"]
    } else {
        &["vllm"]
    };
    if let Some(exe) = find_exe_in_dirs_or_path(vllm_names, extra_dirs) {
        return Some(SafeTensorsRuntime::Vllm(exe));
    }

    let sglang_names: &[&str] = if cfg!(windows) {
        &["sglang.exe", "sglang"]
    } else {
        &["sglang"]
    };
    if let Some(exe) = find_exe_in_dirs_or_path(sglang_names, extra_dirs) {
        return Some(SafeTensorsRuntime::Sglang(exe));
    }

    let tf_names: &[&str] = if cfg!(windows) {
        &["transformers.exe", "transformers"]
    } else {
        &["transformers"]
    };
    if let Some(exe) = find_exe_in_dirs_or_path(tf_names, extra_dirs) {
        return Some(SafeTensorsRuntime::Transformers(exe));
    }

    None
}

fn split_shell_words(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes: Option<char> = None;
    for ch in input.chars() {
        match in_quotes {
            Some(q) if ch == q => {
                in_quotes = None;
            }
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                in_quotes = Some(ch);
            }
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Builds `(program, args)` for a discovered [`SafeTensorsRuntime`].
/// For `mistralrs-server`, automatically appends `--isq Q4K` when model weights exceed 85% of
/// detected VRAM (unless `--isq` is already present in `extra_args`).
pub fn build_safetensors_launch_command(
    runtime: &SafeTensorsRuntime,
    model_dir: &Path,
    port: u16,
    weight_bytes: u64,
    detected_vram_bytes: Option<u64>,
    extra_args: &[String],
) -> Result<(PathBuf, Vec<String>), LocalLlamaError> {
    let model_str = model_dir.to_string_lossy().into_owned();
    let port_str = port.to_string();
    let clean_extra: Vec<String> = extra_args
        .iter()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();

    match runtime {
        SafeTensorsRuntime::MistralRs(exe) => {
            let mut args = vec!["--port".to_string(), port_str];
            let has_isq = clean_extra
                .iter()
                .any(|a| a.eq_ignore_ascii_case("--isq") || a.starts_with("--isq="));
            if !has_isq
                && let Some(vram) = detected_vram_bytes
                && vram > 0
                && weight_bytes > (vram.saturating_mul(85) / 100)
            {
                args.push("--isq".to_string());
                args.push("Q4K".to_string());
            }
            args.push("plain".to_string());
            args.push("-m".to_string());
            args.push(model_str);
            args.extend(clean_extra);
            Ok((exe.clone(), args))
        }
        SafeTensorsRuntime::Vllm(exe) => {
            let mut args = vec![
                "serve".to_string(),
                model_str,
                "--host".to_string(),
                LOOPBACK_HOST.to_string(),
                "--port".to_string(),
                port_str,
            ];
            args.extend(clean_extra);
            Ok((exe.clone(), args))
        }
        SafeTensorsRuntime::Sglang(exe) => {
            let mut args = vec![
                "--model-path".to_string(),
                model_str,
                "--host".to_string(),
                LOOPBACK_HOST.to_string(),
                "--port".to_string(),
                port_str,
            ];
            args.extend(clean_extra);
            Ok((exe.clone(), args))
        }
        SafeTensorsRuntime::Transformers(exe) => {
            let mut args = vec![
                "serve".to_string(),
                "--host".to_string(),
                LOOPBACK_HOST.to_string(),
                "--port".to_string(),
                port_str,
            ];
            args.extend(clean_extra);
            Ok((exe.clone(), args))
        }
        SafeTensorsRuntime::CustomCommand(template) => {
            let has_placeholders = template.contains("{model}")
                || template.contains("{port}")
                || template.contains("{host}");
            let expanded = template
                .replace("{model}", &model_str)
                .replace("{port}", &port_str)
                .replace("{host}", LOOPBACK_HOST);
            let mut tokens = split_shell_words(&expanded);
            if tokens.is_empty() {
                return Err(LocalLlamaError::ServerStartFailed(
                    "Configured SafeTensors runner command is empty".into(),
                ));
            }
            let prog = PathBuf::from(tokens.remove(0));
            if !has_placeholders {
                tokens.push("--host".to_string());
                tokens.push(LOOPBACK_HOST.to_string());
                tokens.push("--port".to_string());
                tokens.push(port_str);
                tokens.push("--model".to_string());
                tokens.push(model_str);
            }
            tokens.extend(clean_extra);
            Ok((prog, tokens))
        }
    }
}

struct LocalSafeTensorsInner {
    client: Client,
    config: StdRwLock<SafeTensorsLaunchConfig>,
    on_child_spawned: StdRwLock<Option<ChildPidCallback>>,
    extra_search_dirs: StdRwLock<Vec<PathBuf>>,
    base_start_port: AtomicUsize,
    health_timeout_ms: AtomicI64,
    lifecycle: AsyncMutex<ManagedExternalChild>,
    memory_events: MemoryEvents,
    status: StdRwLock<LocalEngineStatusSnapshot>,
    delegated_to_basalt: StdRwLock<Option<(PathBuf, std::sync::Weak<LocalBasaltInner>)>>,
}

impl Drop for LocalSafeTensorsInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.lifecycle.try_lock() {
            guard.kill_sync_on_drop();
        }
    }
}

/// Managed loopback OpenAI-compatible inference engine for HuggingFace SafeTensors directories.
/// Automatically delegates custom Basalt architectures (such as `inkling2_loop`) to a sibling
/// `.basalt` pack via [`LocalBasaltEngine`] when present.
#[derive(Clone)]
pub struct LocalSafeTensorsEngine {
    inner: Arc<LocalSafeTensorsInner>,
}

impl LocalSafeTensorsEngine {
    pub fn new(client: Client, config: SafeTensorsLaunchConfig) -> Self {
        Self {
            inner: Arc::new(LocalSafeTensorsInner {
                client,
                config: StdRwLock::new(config),
                on_child_spawned: StdRwLock::new(None),
                extra_search_dirs: StdRwLock::new(Vec::new()),
                base_start_port: AtomicUsize::new(DEFAULT_SAFETENSORS_PORT as usize),
                health_timeout_ms: AtomicI64::new(DEFAULT_ENGINE_HEALTH_TIMEOUT.as_millis() as i64),
                lifecycle: AsyncMutex::new(ManagedExternalChild::default()),
                memory_events: MemoryEvents::default(),
                status: StdRwLock::new(LocalEngineStatusSnapshot::default()),
                delegated_to_basalt: StdRwLock::new(None),
            }),
        }
    }

    pub fn set_child_pid_callback(&self, cb: Option<ChildPidCallback>) {
        *write_recover(&self.inner.on_child_spawned) = cb;
    }

    pub(crate) fn set_memory_callback(&self, cb: Arc<dyn Fn(Option<String>) + Send + Sync>) {
        self.inner.memory_events.set(cb);
    }

    pub fn config(&self) -> SafeTensorsLaunchConfig {
        read_recover(&self.inner.config).clone()
    }

    pub fn update_config(&self, config: SafeTensorsLaunchConfig) {
        *write_recover(&self.inner.config) = config;
    }

    pub fn set_runtime_cmd(&self, cmd: String) {
        write_recover(&self.inner.config).runtime_cmd = cmd.trim().to_string();
    }

    pub fn with_extra_search_dirs(self, dirs: Vec<PathBuf>) -> Self {
        *write_recover(&self.inner.extra_search_dirs) = dirs;
        self
    }

    pub fn status_snapshot(&self) -> LocalEngineStatusSnapshot {
        if let Some((path, owner)) = read_recover(&self.inner.delegated_to_basalt).as_ref() {
            let Some(owner) = owner.upgrade() else {
                return LocalEngineStatusSnapshot::default();
            };
            let live = read_recover(&owner.status).clone();
            if live
                .active_model_path
                .as_ref()
                .is_some_and(|active| active != path)
            {
                return LocalEngineStatusSnapshot::default();
            }
            return live;
        }
        read_recover(&self.inner.status).clone()
    }

    pub fn delegated_basalt_path(&self) -> Option<PathBuf> {
        read_recover(&self.inner.delegated_to_basalt)
            .as_ref()
            .map(|(path, _)| path.clone())
    }

    pub async fn shutdown(&self) {
        let mut st = self.inner.lifecycle.lock().await;
        st.shutdown().await;
        *write_recover(&self.inner.delegated_to_basalt) = None;
        *write_recover(&self.inner.status) = LocalEngineStatusSnapshot::default();
    }

    /// Starts (or reuses) a SafeTensors loopback server for `model_dir`, or automatically routes
    /// custom architectures like `inkling2_loop` to a sibling `.basalt` pack via `basalt`.
    pub async fn ensure_started(
        &self,
        model_dir: &Path,
        basalt: Option<&LocalBasaltEngine>,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<LocalEngineStatusSnapshot, LocalLlamaError> {
        if is_cancelled(cancel_rx) {
            return Err(LocalLlamaError::Cancelled);
        }
        if !model_dir.is_dir() || !model_dir.join("config.json").is_file() {
            return Err(LocalLlamaError::ModelNotFound(
                model_dir.display().to_string(),
            ));
        }

        let meta = parse_safetensors_config(&model_dir.join("config.json")).unwrap_or_default();
        if requires_basalt_delegation(&meta) {
            if let Some(sibling_basalt) = find_sibling_basalt_pack(model_dir) {
                if let Some(basalt_engine) = basalt {
                    info!(
                        safetensors_dir = %model_dir.display(),
                        sibling_basalt = %sibling_basalt.display(),
                        "delegating custom SafeTensors architecture to sibling .basalt pack"
                    );
                    let snap = basalt_engine
                        .ensure_started(&sibling_basalt, cancel_rx)
                        .await?;
                    *write_recover(&self.inner.delegated_to_basalt) = Some((
                        snap.active_model_path.clone().unwrap_or(sibling_basalt),
                        Arc::downgrade(&basalt_engine.inner),
                    ));
                    *write_recover(&self.inner.status) = snap.clone();
                    return Ok(snap);
                }
                let msg = format!(
                    "Model '{}' uses custom architecture '{}' which requires Basalt/Adamant. A sibling packed file was found at '{}'; configure basalt.exe in Settings -> Local AI to run it.",
                    model_dir.display(),
                    meta.model_type.as_deref().unwrap_or("custom"),
                    sibling_basalt.display()
                );
                return Err(LocalLlamaError::ServerStartFailed(msg));
            }
            let msg = format!(
                "Model '{}' uses custom architecture '{}' which is not supported directly by generic SafeTensors runners. Convert it to a .basalt pack with Adamant's tools/convert/convert.py and run it via Basalt.",
                model_dir.display(),
                meta.model_type.as_deref().unwrap_or("custom"),
            );
            return Err(LocalLlamaError::ServerStartFailed(msg));
        }

        *write_recover(&self.inner.delegated_to_basalt) = None;

        let canonical = crate::local_llama::strip_windows_verbatim_prefix(
            &std::fs::canonicalize(model_dir).unwrap_or_else(|_| model_dir.to_path_buf()),
        );
        let cfg = self.config();
        let mut st = self.inner.lifecycle.lock().await;

        if st.active_model_path.as_ref() == Some(&canonical)
            && st.is_alive()
            && st.base_url.is_some()
        {
            return Ok(self.status_snapshot());
        }

        st.shutdown().await;
        {
            let mut snap = write_recover(&self.inner.status);
            *snap = LocalEngineStatusSnapshot::default();
            snap.state = LocalEngineState::Initializing;
            snap.active_model_path = Some(canonical.clone());
            snap.last_error = None;
        }

        let extra_dirs = read_recover(&self.inner.extra_search_dirs).clone();
        let runtime = discover_safetensors_runtime(
            (!cfg.runtime_cmd.trim().is_empty()).then_some(cfg.runtime_cmd.as_str()),
            &extra_dirs,
        )
        .ok_or_else(|| {
            let msg = "No SafeTensors inference runtime found. Drop mistralrs-server.exe into the Gestu app folder or %LOCALAPPDATA%\\Gestu (or PATH), or configure a custom SafeTensors runner command (e.g. mistralrs-server / vllm / sglang) in Settings -> Local AI.".to_string();
            let mut snap = write_recover(&self.inner.status);
            snap.state = LocalEngineState::Error;
            snap.last_error = Some(msg.clone());
            LocalLlamaError::ServerStartFailed(msg)
        })?;

        let _start = crate::model_fit::START.lock().await;
        let (weight_bytes, vram_bytes, fit_note) =
            crate::model_fit::inspect_runner_advisory(canonical.clone(), cfg.vram_budget_mb).await;
        if let Some(note) = fit_note {
            info!(%note, "safetensors launch memory advisory");
        }
        if is_cancelled(cancel_rx) {
            write_recover(&self.inner.status).state = LocalEngineState::Uninitialized;
            return Err(LocalLlamaError::Cancelled);
        }
        let start_port = self.inner.base_start_port.load(Ordering::SeqCst) as u16;
        let port = find_free_loopback_port(start_port).ok_or_else(|| {
            LocalLlamaError::ServerStartFailed(format!(
                "No free loopback port available starting at {start_port}"
            ))
        })?;
        let base_url = format!("http://{LOOPBACK_HOST}:{port}");
        let (program, args) = build_safetensors_launch_command(
            &runtime,
            &canonical,
            port,
            weight_bytes,
            vram_bytes,
            &cfg.extra_args,
        )?;
        let redacted = crate::local_llama::redact_launch_args(&args);

        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            let msg = format!(
                "Failed to spawn SafeTensors runtime {}: {e}",
                program.display()
            );
            let mut snap = write_recover(&self.inner.status);
            snap.state = LocalEngineState::Error;
            snap.last_error = Some(msg.clone());
            LocalLlamaError::ServerStartFailed(msg)
        })?;

        if let Some(pid) = child.id()
            && let Some(cb) = read_recover(&self.inner.on_child_spawned).as_ref()
        {
            cb(pid);
        }

        let tail = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let stdout_task = child
            .stdout
            .take()
            .map(|r| drain_lines_to_debug(r, "safetensors_server", tail.clone()));
        let stderr_task = child
            .stderr
            .take()
            .map(|r| drain_lines_to_debug(r, "safetensors_server", tail.clone()));

        let timeout =
            Duration::from_millis(self.inner.health_timeout_ms.load(Ordering::SeqCst) as u64);
        let ready = wait_for_openai_models_ready(
            &self.inner.client,
            &mut child,
            &base_url,
            timeout,
            cancel_rx,
        )
        .await;

        match ready {
            Ok(Some(advertised_model)) => {
                let dir_name = canonical
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("safetensors")
                    .to_string();
                let model_name = if advertised_model.is_empty() {
                    dir_name
                } else {
                    advertised_model
                };
                let ctx_tokens = meta.context_length.unwrap_or(32_768).min(1_048_576);
                st.child = Some(child);
                st.monitor = Some(Monitor::spawn(
                    &self.inner,
                    true,
                    |inner, session, sample| async move {
                        ManagedExternalChild::memory_tick(
                            &inner.lifecycle,
                            &inner.status,
                            &inner.memory_events,
                            session,
                            sample,
                        )
                        .await;
                    },
                ));
                st.stdout_task = stdout_task;
                st.stderr_task = stderr_task;
                st.base_url = Some(base_url.clone());
                st.api_key = None;
                st.model_name = Some(model_name.clone());
                st.active_model_path = Some(canonical.clone());
                st.vision_enabled = meta.supports_vision;
                st.context_window_tokens = ctx_tokens;

                let mut snap = write_recover(&self.inner.status);
                snap.state = LocalEngineState::Ready;
                snap.active_model_id = Some(model_name);
                snap.active_model_path = Some(canonical);
                snap.active_server_url = Some(base_url);
                snap.active_backend = Some(HardwareBackend::Auto);
                snap.is_managed_process = true;
                snap.vision_enabled = meta.supports_vision;
                snap.context_window_tokens = ctx_tokens;
                snap.last_launch_args_redacted = redacted;
                snap.last_error = None;
                Ok(snap.clone())
            }
            Ok(None) => {
                let exit = child.try_wait().ok().flatten();
                terminate_managed_child(child, stdout_task, stderr_task).await;
                let logs_tail = lock_recover(&tail).join(" | ");
                let msg = match exit {
                    Some(code) if !logs_tail.is_empty() => {
                        format!("SafeTensors server exited ({code}) on port {port}: {logs_tail}")
                    }
                    Some(code) => format!("SafeTensors server exited ({code}) on port {port}"),
                    None if !logs_tail.is_empty() => {
                        format!("SafeTensors server timed out on port {port}: {logs_tail}")
                    }
                    None => format!("SafeTensors server timed out on port {port}"),
                };
                let mut snap = write_recover(&self.inner.status);
                snap.state = LocalEngineState::Error;
                snap.last_error = Some(msg.clone());
                Err(LocalLlamaError::ServerStartFailed(msg))
            }
            Err(err) => {
                terminate_managed_child(child, stdout_task, stderr_task).await;
                record_load_error(&self.inner.status, &self.inner.memory_events, &err);
                Err(err)
            }
        }
    }

    pub async fn stream_chat<F>(
        &self,
        model_dir: &Path,
        basalt: Option<&LocalBasaltEngine>,
        req: StreamRequest<'_>,
        cancel_rx: Option<&watch::Receiver<bool>>,
        on_event: F,
    ) -> Result<StreamingChatResponse, LlmError>
    where
        F: FnMut(StreamEvent) + Send,
    {
        self.ensure_started(model_dir, basalt, cancel_rx).await?;
        if let Some(sibling_basalt) = self.delegated_basalt_path()
            && let Some(basalt_engine) = basalt
        {
            return basalt_engine
                .stream_chat(&sibling_basalt, req, cancel_rx, on_event)
                .await;
        }
        let (base_url, api_key, model_name, vision, lease) = {
            let st = self.inner.lifecycle.lock().await;
            (
                st.base_url
                    .clone()
                    .ok_or_else(|| LlmError::Generic("SafeTensors server is not running".into()))?,
                st.api_key.clone(),
                st.model_name
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
                st.vision_enabled,
                st.monitor.as_ref().map(|m| m.subscribe()),
            )
        };
        let cfg = self.config();
        let stream = stream_openai_local_chat(
            &self.inner.client,
            &base_url,
            &model_name,
            api_key.as_deref(),
            vision,
            cfg.max_output_tokens,
            false,
            req.messages,
            req.system_prompt,
            req.tools,
            ThinkingDepth::from_wire(&req.credentials.thinking_effort),
            req.request_timeout,
            cancel_rx,
            on_event,
        );
        runtime_memory::protect(lease, stream).await
    }
}

async fn wait_for_openai_models_ready(
    client: &Client,
    child: &mut Child,
    base_url: &str,
    timeout: Duration,
    cancel_rx: Option<&watch::Receiver<bool>>,
) -> Result<Option<String>, LocalLlamaError> {
    let deadline = Instant::now() + timeout;
    loop {
        if is_cancelled(cancel_rx) {
            return Err(LocalLlamaError::Cancelled);
        }
        if matches!(child.try_wait(), Ok(Some(_))) {
            return Ok(None);
        }

        if let Ok(resp) = client
            .get(format!("{base_url}/v1/models"))
            .timeout(DEFAULT_ENGINE_PROBE_TIMEOUT)
            .send()
            .await
            && resp.status().is_success()
        {
            let advertised = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| {
                    v.get("data")
                        .and_then(|d| d.as_array())
                        .and_then(|a| a.first())
                        .and_then(|m| m.get("id"))
                        .and_then(|id| id.as_str())
                        .map(ToString::to_string)
                })
                .unwrap_or_default();
            return Ok(Some(advertised));
        }

        if let Ok(resp) = client
            .get(format!("{base_url}/health"))
            .timeout(DEFAULT_ENGINE_PROBE_TIMEOUT)
            .send()
            .await
            && resp.status().is_success()
        {
            return Ok(Some(String::new()));
        }

        if Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LocalLlamaError::Cancelled),
            _ = tokio::time::sleep(DEFAULT_ENGINE_HEALTH_POLL) => {}
        }
    }
}

// -----------------------------------------------------------------------------
// Unified LocalModelManager (GGUF + Basalt + SafeTensors)
// -----------------------------------------------------------------------------

/// Unified local inference coordinator wrapping GGUF (`LocalLlamaEngine`), Basalt/Adamant
/// (`LocalBasaltEngine`), and HuggingFace SafeTensors (`LocalSafeTensorsEngine`).
/// Automatically shuts down the previous runtime when switching formats so VRAM stays clean.
#[derive(Clone)]
pub struct LocalModelManager {
    llama: LocalLlamaEngine,
    basalt: LocalBasaltEngine,
    safetensors: LocalSafeTensorsEngine,
    active_format: Arc<StdRwLock<Option<LocalModelFormat>>>,
}

impl LocalModelManager {
    pub fn new(
        client: Client,
        llama: LocalLlamaEngine,
        basalt_cfg: BasaltLaunchConfig,
        safetensors_cfg: SafeTensorsLaunchConfig,
    ) -> Self {
        Self {
            llama,
            basalt: LocalBasaltEngine::new(client.clone(), basalt_cfg),
            safetensors: LocalSafeTensorsEngine::new(client, safetensors_cfg),
            active_format: Arc::new(StdRwLock::new(None)),
        }
    }

    pub fn llama(&self) -> &LocalLlamaEngine {
        &self.llama
    }

    pub fn basalt(&self) -> &LocalBasaltEngine {
        &self.basalt
    }

    pub fn safetensors(&self) -> &LocalSafeTensorsEngine {
        &self.safetensors
    }

    pub fn set_child_pid_callback(&self, cb: Option<ChildPidCallback>) {
        self.llama.set_child_pid_callback(cb.clone());
        self.basalt.set_child_pid_callback(cb.clone());
        self.safetensors.set_child_pid_callback(cb);
    }

    pub fn set_basalt_exe_path(&self, path: String) {
        self.basalt.set_basalt_exe_path(path);
    }

    pub fn set_safetensors_runtime_cmd(&self, cmd: String) {
        self.safetensors.set_runtime_cmd(cmd);
    }

    pub fn active_format(&self) -> Option<LocalModelFormat> {
        *read_recover(&self.active_format)
    }

    pub fn discover_models(&self) -> Vec<DiscoveredLocalModel> {
        let cfg = self.llama.config();
        discover_all_local_models_in(&cfg.effective_models_dir(), &cfg.extra_model_dirs)
    }

    pub fn discover_model_entries(&self) -> Vec<LocalModelEntry> {
        let cfg = self.llama.config();
        discover_unified_local_model_entries_in(&cfg.effective_models_dir(), &cfg.extra_model_dirs)
    }

    pub fn status_snapshot(&self) -> LocalEngineStatusSnapshot {
        match self.active_format() {
            Some(LocalModelFormat::Basalt) => self.basalt.status_snapshot(),
            Some(LocalModelFormat::SafeTensors) => self.safetensors.status_snapshot(),
            _ => self.llama.status_snapshot(),
        }
    }

    pub async fn ensure_started(
        &self,
        model_id_or_path: &str,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<LocalEngineStatusSnapshot, LocalLlamaError> {
        let cfg = self.llama.config();
        let resolved = resolve_local_model_in(
            &cfg.effective_models_dir(),
            &cfg.extra_model_dirs,
            model_id_or_path,
        );

        let target_format = resolved
            .as_ref()
            .map(|m| m.format)
            .unwrap_or(LocalModelFormat::Gguf);

        // Unload other engines if switching formats so VRAM is released cleanly.
        let prev = self.active_format();
        if prev != Some(target_format) {
            match prev {
                Some(LocalModelFormat::Gguf) => self.llama.shutdown().await,
                Some(LocalModelFormat::Basalt) => self.basalt.shutdown().await,
                Some(LocalModelFormat::SafeTensors) => {
                    self.safetensors.shutdown().await;
                    if target_format != LocalModelFormat::Basalt {
                        self.basalt.shutdown().await;
                    }
                }
                None => {}
            }
        }

        let snap = match target_format {
            LocalModelFormat::Gguf => {
                self.llama
                    .ensure_started(model_id_or_path, cancel_rx)
                    .await?
            }
            LocalModelFormat::Basalt => {
                let path = resolved
                    .as_ref()
                    .map(|m| m.file_path.as_path())
                    .unwrap_or_else(|| Path::new(model_id_or_path));
                self.basalt.ensure_started(path, cancel_rx).await?
            }
            LocalModelFormat::SafeTensors => {
                let path = resolved
                    .as_ref()
                    .map(|m| m.file_path.as_path())
                    .unwrap_or_else(|| Path::new(model_id_or_path));
                self.safetensors
                    .ensure_started(path, Some(&self.basalt), cancel_rx)
                    .await?
            }
        };
        *write_recover(&self.active_format) = Some(target_format);
        Ok(snap)
    }

    pub async fn stream_chat<F>(
        &self,
        req: StreamRequest<'_>,
        cancel_rx: Option<&watch::Receiver<bool>>,
        on_event: F,
    ) -> Result<StreamingChatResponse, LlmError>
    where
        F: FnMut(StreamEvent) + Send,
    {
        let cfg = self.llama.config();
        let selector = req.credentials.model_id.trim();
        let resolved =
            resolve_local_model_in(&cfg.effective_models_dir(), &cfg.extra_model_dirs, selector);

        match resolved.as_ref().map(|m| m.format) {
            Some(LocalModelFormat::Basalt) => {
                let path = &resolved.as_ref().unwrap().file_path;
                if self.active_format() == Some(LocalModelFormat::Gguf) {
                    self.llama.shutdown().await;
                }
                *write_recover(&self.active_format) = Some(LocalModelFormat::Basalt);
                self.basalt
                    .stream_chat(path, req, cancel_rx, on_event)
                    .await
            }
            Some(LocalModelFormat::SafeTensors) => {
                let path = &resolved.as_ref().unwrap().file_path;
                if self.active_format() == Some(LocalModelFormat::Gguf) {
                    self.llama.shutdown().await;
                }
                *write_recover(&self.active_format) = Some(LocalModelFormat::SafeTensors);
                self.safetensors
                    .stream_chat(path, Some(&self.basalt), req, cancel_rx, on_event)
                    .await
            }
            _ => {
                if matches!(
                    self.active_format(),
                    Some(LocalModelFormat::Basalt | LocalModelFormat::SafeTensors)
                ) {
                    self.basalt.shutdown().await;
                    self.safetensors.shutdown().await;
                }
                *write_recover(&self.active_format) = Some(LocalModelFormat::Gguf);
                self.llama.stream_chat(req, cancel_rx, on_event).await
            }
        }
    }

    pub async fn shutdown(&self) {
        self.llama.shutdown().await;
        self.basalt.shutdown().await;
        self.safetensors.shutdown().await;
        *write_recover(&self.active_format) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn runtime_memory_dedicated_runners_report_advisory_without_stopping() {
        use crate::runtime_memory::tests::{critical, dummy_child, low};
        let client = Client::new();
        let basalt = LocalBasaltEngine::new(client.clone(), Default::default());
        let hf = LocalSafeTensorsEngine::new(client, Default::default());
        for delegated in [false, true] {
            let (lifecycle, status, events) = if delegated {
                *write_recover(&hf.inner.delegated_to_basalt) =
                    Some((PathBuf::from("dummy.basalt"), Arc::downgrade(&basalt.inner)));
                (
                    &basalt.inner.lifecycle,
                    &basalt.inner.status,
                    &basalt.inner.memory_events,
                )
            } else {
                (
                    &hf.inner.lifecycle,
                    &hf.inner.status,
                    &hf.inner.memory_events,
                )
            };
            let session = Monitor::new(true);
            {
                let mut state = lifecycle.lock().await;
                state.child = Some(dummy_child());
                state.monitor = Some(session.clone());
                write_recover(status).state = LocalEngineState::Ready;
            }
            ManagedExternalChild::memory_tick(lifecycle, status, events, session.clone(), low())
                .await;
            assert_eq!(hf.status_snapshot().state, LocalEngineState::Ready);
            assert!(lifecycle.lock().await.is_alive());
            ManagedExternalChild::memory_tick(lifecycle, status, events, session, critical()).await;
            assert!(lifecycle.lock().await.is_alive());
            assert_eq!(hf.status_snapshot().state, LocalEngineState::Ready);
            assert!(
                hf.status_snapshot()
                    .memory_status
                    .unwrap()
                    .contains("advisory")
            );
            lifecycle.lock().await.shutdown().await;
        }
    }

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn basalt_command_and_thinking_controls() {
        let root = make_temp_dir("gestu-basalt-cmd");
        let bin_dir = root.join("bin");
        let serve_dir = root.join("serve");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&serve_dir).unwrap();
        let exe = bin_dir.join(if cfg!(windows) {
            "basalt.exe"
        } else {
            "basalt"
        });
        std::fs::write(&exe, b"stub").unwrap();
        std::fs::write(serve_dir.join("server.py"), b"# stub").unwrap();

        let found = find_basalt_executable(Some(root.to_str().unwrap()), &[]).unwrap();
        assert_eq!(found, exe);

        let model = root.join("Inkling-2-Mini-NVFP4-q8.basalt");
        let cfg = BasaltLaunchConfig {
            gpu_indices: "0".into(),
            ..Default::default()
        };
        let (prog, args, work_dir) =
            build_basalt_serve_command(&exe, &model, 8190, Some("secret-key"), &cfg);
        assert_eq!(prog, exe);
        assert_eq!(work_dir.as_deref(), Some(root.as_path()));
        assert_eq!(args[0], "serve");
        assert!(args.windows(2).any(|w| w == ["--host", "127.0.0.1"]));
        assert!(args.windows(2).any(|w| w == ["--port", "8190"]));
        assert!(args.windows(2).any(|w| w == ["--gpu", "0"]));
        assert!(args.windows(2).any(|w| w == ["--api-key", "secret-key"]));
        assert!(args.windows(2).any(|w| w == ["--max-context", "16384"]));
        assert!(args.windows(2).any(|w| w == ["--kv", "fp8"]));

        let mut body_off = json!({});
        apply_basalt_thinking(&mut body_off, ThinkingDepth::Off);
        assert_eq!(body_off["reasoning_effort"], "none");
        assert_eq!(body_off["reasoning_budget_tokens"], 0);

        let mut body_med = json!({});
        apply_basalt_thinking(&mut body_med, ThinkingDepth::Medium);
        assert_eq!(body_med["reasoning_effort"], "medium");
        assert_eq!(body_med["reasoning_budget_tokens"], 2048);

        let mut body_max = json!({});
        apply_basalt_thinking(&mut body_max, ThinkingDepth::Max);
        assert_eq!(body_max["reasoning_effort"], "high");
        assert!(body_max.get("reasoning_budget_tokens").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn safetensors_runtime_discovery_and_isq_threshold() {
        let root = make_temp_dir("gestu-st-runtime");
        let mistral_exe = root.join(if cfg!(windows) {
            "mistralrs-server.exe"
        } else {
            "mistralrs-server"
        });
        std::fs::write(&mistral_exe, b"stub").unwrap();

        // Explicit user command takes precedence over discovered mistralrs-server.
        let custom = discover_safetensors_runtime(
            Some("my-runner --port {port} --model {model}"),
            std::slice::from_ref(&root),
        )
        .unwrap();
        assert!(matches!(custom, SafeTensorsRuntime::CustomCommand(_)));

        let model_dir = root.join("Llama-3-8B");
        let (prog, args) =
            build_safetensors_launch_command(&custom, &model_dir, 8290, 0, None, &[]).unwrap();
        assert_eq!(prog, PathBuf::from("my-runner"));
        assert!(args.windows(2).any(|w| w == ["--port", "8290"]));
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--model" && w[1].contains("Llama-3-8B"))
        );

        // mistralrs-server adds `--isq Q4K` when weights exceed 85% of VRAM, omits when it fits.
        let mistral = SafeTensorsRuntime::MistralRs(mistral_exe.clone());
        let vram_12gb = 12 * 1024 * 1024 * 1024u64;
        let (_, args_big) = build_safetensors_launch_command(
            &mistral,
            &model_dir,
            8290,
            15 * 1024 * 1024 * 1024,
            Some(vram_12gb),
            &[],
        )
        .unwrap();
        assert!(args_big.windows(2).any(|w| w == ["--isq", "Q4K"]));
        assert!(args_big.windows(2).any(|w| w == ["--port", "8290"]));
        assert!(args_big.contains(&"plain".to_string()));

        let (_, args_small) = build_safetensors_launch_command(
            &mistral,
            &model_dir,
            8290,
            4 * 1024 * 1024 * 1024,
            Some(vram_12gb),
            &[],
        )
        .unwrap();
        assert!(!args_small.iter().any(|a| a == "--isq"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn safetensors_inkling_without_basalt_gives_actionable_hint_and_generic_without_runtime_explains_setup()
     {
        let root = make_temp_dir("gestu-st-hints");
        let inkling_dir = root.join("Inkling-2-Mini");
        std::fs::create_dir_all(&inkling_dir).unwrap();
        std::fs::write(
            inkling_dir.join("config.json"),
            r#"{"model_type":"inkling2_loop","architectures":["Inkling2LoopForConditionalGeneration"]}"#,
        )
        .unwrap();
        std::fs::write(inkling_dir.join("model.safetensors"), vec![0u8; 512]).unwrap();
        std::fs::write(root.join("Inkling-2-Mini-NVFP4-q8.basalt"), vec![0u8; 512]).unwrap();

        let engine = LocalSafeTensorsEngine::new(Client::new(), SafeTensorsLaunchConfig::default());
        let err = engine
            .ensure_started(&inkling_dir, None, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Inkling-2-Mini-NVFP4-q8.basalt"), "got: {err}");
        assert!(err.contains("basalt.exe"), "got: {err}");

        // Generic SafeTensors model without any runtime installed gives clear mistralrs setup hint
        // (only assert when mistralrs/vllm/sglang/transformers are absent on this machine).
        let generic_dir = root.join("Qwen-Generic");
        std::fs::create_dir_all(&generic_dir).unwrap();
        std::fs::write(generic_dir.join("config.json"), r#"{"model_type":"qwen2"}"#).unwrap();
        std::fs::write(generic_dir.join("model.safetensors"), vec![0u8; 512]).unwrap();
        if discover_safetensors_runtime(None, &[]).is_none() {
            let err2 = engine
                .ensure_started(&generic_dir, None, None)
                .await
                .unwrap_err()
                .to_string();
            assert!(err2.contains("mistralrs-server.exe"), "got: {err2}");
            assert!(err2.contains("Settings -> Local AI"), "got: {err2}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn stream_openai_local_chat_parses_reasoning_text_and_usage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf).await;
            let body = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hi from Basalt\"}}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":10,\"prompt_cache_hit_tokens\":20}}\n\n",
                "data: [DONE]\n\n"
            );
            let _ = stream.write_all(body.as_bytes()).await;
            let _ = stream.shutdown().await;
        });

        let resp = stream_openai_local_chat(
            &Client::new(),
            &format!("http://{addr}"),
            "inkling-2-mini",
            None,
            false,
            0,
            true,
            &[],
            Some("System"),
            &[],
            ThinkingDepth::Medium,
            None,
            None,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(resp.reasoning.as_deref(), Some("plan"));
        assert_eq!(resp.text, "Hi from Basalt");
        assert_eq!(resp.usage.input_tokens, Some(50));
        assert_eq!(resp.usage.output_tokens, Some(10));
        assert_eq!(resp.usage.cache_hit_tokens, Some(20));
        assert_eq!(resp.usage.cache_miss_tokens, Some(30));
    }
}
