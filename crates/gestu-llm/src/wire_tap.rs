//! Optional live wire-tap emitter forwarding sanitized turn telemetry to Context Mind's
//! `POST /tap/ingest` endpoint (`http://127.0.0.1:8795/tap/ingest`).
//!
//! Security & privacy invariants (mirroring Android's `LiveWireTapClient.kt`):
//! - Zero-op unless explicitly enabled (setting or `GESTU_LIVE_WIRE_TAP=1`) and NEVER emits
//!   under Total Privacy Mode.
//! - Only permits loopback (`127.0.0.1` / `localhost` / `[::1]`) endpoints by default to avoid
//!   accidental exfiltration; never transmits API keys, authorization headers, or raw binaries.
//! - Runs detached with tight connect/request timeouts (750 ms / 1500 ms) so an offline
//!   Context Mind server never adds latency or errors to a user chat turn.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gestu_storage::models::{ChatMessage, ChatRole, MessagePart, ToolCallRecord};
use reqwest::Client;
use serde_json::{Value, json};

use crate::catalog::{ApiProtocol, ServiceDef};
use crate::stream::ToolSchema;

pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:8795/tap/ingest";

static SEQ_COUNTER: AtomicU64 = AtomicU64::new(0);
static TAP_CLIENT: OnceLock<Client> = OnceLock::new();

fn tap_client() -> &'static Client {
    TAP_CLIENT.get_or_init(|| {
        Client::builder()
            .connect_timeout(Duration::from_millis(750))
            .timeout(Duration::from_millis(1_500))
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut it = text.chars();
    let out: String = it.by_ref().take(max_chars).collect();
    out
}

fn is_loopback_endpoint(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

pub struct WireTapExchange<'a> {
    pub service: &'a ServiceDef,
    pub model_id: &'a str,
    pub system_prompt: Option<&'a str>,
    pub schemas: &'a [ToolSchema],
    pub request_messages: &'a [ChatMessage],
    pub response_text: &'a str,
    pub reasoning_chars: usize,
    pub tool_calls: &'a [ToolCallRecord],
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_hit_tokens: i64,
    pub cache_miss_tokens: i64,
    pub duration_ms: u64,
    pub status: u16,
    /// Optional agent hierarchy tag for Context Mind's Swarm topology (`main` or `main/<role>`).
    pub agent: Option<&'a str>,
}

/// Builds the sanitized JSON payload expected by Context Mind's `POST /tap/ingest`
/// (`parseWireExchange` in `live.mjs`).
pub fn build_ingest_payload(seq: u64, ex: &WireTapExchange<'_>) -> Value {
    let url_path = match ex.service.protocol {
        ApiProtocol::AnthropicMessages => "/v1/messages".to_string(),
        ApiProtocol::GeminiGenerateContent => {
            format!("/v1beta/models/{}:streamGenerateContent", ex.model_id)
        }
        _ => "/v1/chat/completions".to_string(),
    };

    let sys = ex.system_prompt.unwrap_or("");
    let request_obj = match ex.service.protocol {
        ApiProtocol::AnthropicMessages => {
            let tools: Vec<Value> = ex
                .schemas
                .iter()
                .map(|s| {
                    json!({
                        "name": s.name,
                        "description": truncate_chars(&s.description, 400),
                        "input_schema": s.parameters,
                    })
                })
                .collect();
            let messages: Vec<Value> = ex
                .request_messages
                .iter()
                .map(|m| match m.role {
                    ChatRole::Tool => {
                        let blocks: Vec<Value> = m
                            .parts
                            .iter()
                            .filter_map(|p| match p {
                                MessagePart::ToolResult {
                                    tool_call_id,
                                    content,
                                    ..
                                } => Some(json!({
                                    "type": "tool_result",
                                    "tool_use_id": tool_call_id.as_deref().unwrap_or(""),
                                    "content": truncate_chars(content, 4_000),
                                })),
                                _ => None,
                            })
                            .collect();
                        json!({ "role": "user", "content": blocks })
                    }
                    ChatRole::Assistant => {
                        let mut blocks = Vec::new();
                        for p in &m.parts {
                            match p {
                                MessagePart::Text(t) if !t.trim().is_empty() => {
                                    blocks.push(
                                        json!({ "type": "text", "text": truncate_chars(t, 4_000) }),
                                    );
                                }
                                MessagePart::ToolCall {
                                    id,
                                    name,
                                    arguments,
                                    ..
                                } => {
                                    blocks.push(json!({
                                        "type": "tool_use",
                                        "id": id,
                                        "name": name,
                                        "input": { "_raw": truncate_chars(arguments, 1_000) },
                                    }));
                                }
                                _ => {}
                            }
                        }
                        json!({ "role": "assistant", "content": blocks })
                    }
                    _ => json!({ "role": "user", "content": truncate_chars(&m.text(), 4_000) }),
                })
                .collect();
            json!({
                "model": ex.model_id,
                "system": [{ "type": "text", "text": sys, "cache_control": { "type": "ephemeral" } }],
                "tools": tools,
                "messages": messages,
            })
        }
        ApiProtocol::GeminiGenerateContent => {
            let decls: Vec<Value> = ex
                .schemas
                .iter()
                .map(|s| {
                    json!({
                        "name": s.name,
                        "description": truncate_chars(&s.description, 400),
                        "parameters": s.parameters,
                    })
                })
                .collect();
            let contents: Vec<Value> = ex
                .request_messages
                .iter()
                .map(|m| match m.role {
                    ChatRole::Tool => {
                        let parts: Vec<Value> = m
                            .parts
                            .iter()
                            .filter_map(|p| match p {
                                MessagePart::ToolResult {
                                    tool_name,
                                    tool_call_id,
                                    content,
                                    ..
                                } => Some(json!({
                                    "functionResponse": {
                                        "name": tool_name.as_deref().or(tool_call_id.as_deref()).unwrap_or("tool"),
                                        "response": { "content": truncate_chars(content, 4_000) },
                                    }
                                })),
                                _ => None,
                            })
                            .collect();
                        json!({ "role": "user", "parts": parts })
                    }
                    ChatRole::Assistant => {
                        let mut parts = Vec::new();
                        for p in &m.parts {
                            match p {
                                MessagePart::Text(t) if !t.trim().is_empty() => {
                                    parts.push(json!({ "text": truncate_chars(t, 4_000) }));
                                }
                                MessagePart::ToolCall { name, arguments, .. } => {
                                    parts.push(json!({
                                        "functionCall": {
                                            "name": name,
                                            "args": { "_raw": truncate_chars(arguments, 1_000) },
                                        }
                                    }));
                                }
                                _ => {}
                            }
                        }
                        json!({ "role": "model", "parts": parts })
                    }
                    _ => json!({ "role": "user", "parts": [{ "text": truncate_chars(&m.text(), 4_000) }] }),
                })
                .collect();
            json!({
                "model": ex.model_id,
                "systemInstruction": { "parts": [{ "text": sys }] },
                "tools": [{ "functionDeclarations": decls }],
                "contents": contents,
            })
        }
        _ => {
            let tools: Vec<Value> = ex
                .schemas
                .iter()
                .map(|s| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": s.name,
                            "description": truncate_chars(&s.description, 400),
                            "parameters": s.parameters,
                        }
                    })
                })
                .collect();
            let mut messages = Vec::with_capacity(ex.request_messages.len() + 1);
            if !sys.trim().is_empty() {
                messages.push(json!({ "role": "system", "content": sys }));
            }
            for m in ex.request_messages {
                match m.role {
                    ChatRole::Tool => {
                        for p in &m.parts {
                            if let MessagePart::ToolResult {
                                tool_call_id,
                                tool_name,
                                content,
                                ..
                            } = p
                            {
                                let mut obj = json!({
                                    "role": "tool",
                                    "content": truncate_chars(content, 4_000),
                                });
                                if let Some(id) = tool_call_id {
                                    obj["tool_call_id"] = json!(id);
                                }
                                if let Some(name) = tool_name {
                                    obj["name"] = json!(name);
                                }
                                messages.push(obj);
                            }
                        }
                    }
                    ChatRole::Assistant => {
                        let tcs: Vec<Value> = m
                            .parts
                            .iter()
                            .filter_map(|p| match p {
                                MessagePart::ToolCall {
                                    id,
                                    name,
                                    arguments,
                                    ..
                                } => Some(json!({
                                    "id": id,
                                    "type": "function",
                                    "function": {
                                        "name": name,
                                        "arguments": truncate_chars(arguments, 1_000),
                                    }
                                })),
                                _ => None,
                            })
                            .collect();
                        let mut obj = json!({
                            "role": "assistant",
                            "content": truncate_chars(&m.text(), 4_000),
                        });
                        if !tcs.is_empty() {
                            obj["tool_calls"] = json!(tcs);
                        }
                        messages.push(obj);
                    }
                    _ => {
                        messages.push(json!({
                            "role": "user",
                            "content": truncate_chars(&m.text(), 4_000),
                        }));
                    }
                }
            }
            json!({
                "model": ex.model_id,
                "tools": tools,
                "messages": messages,
            })
        }
    };

    let resp_tool_calls: Vec<Value> = ex
        .tool_calls
        .iter()
        .enumerate()
        .map(|(idx, tc)| {
            json!({
                "id": if tc.id.is_empty() { format!("tap_{seq}_{idx}") } else { tc.id.clone() },
                "name": tc.name,
                "arguments": truncate_chars(&tc.arguments, 500),
            })
        })
        .collect();

    let denom = if ex.cache_hit_tokens + ex.cache_miss_tokens > 0 {
        ex.cache_hit_tokens + ex.cache_miss_tokens
    } else {
        ex.input_tokens
    };
    let mut usage = json!({
        "input": ex.input_tokens,
        "output": ex.output_tokens,
        "hit": ex.cache_hit_tokens,
        "miss": ex.cache_miss_tokens,
    });
    if denom > 0 {
        let pct = ((ex.cache_hit_tokens.saturating_mul(100)) / denom).clamp(0, 100);
        usage["cacheHitPct"] = json!(pct);
    }

    let mut payload = json!({
        "seq": seq,
        "url": url_path,
        "ms": ex.duration_ms,
        "status": ex.status,
        "request": request_obj,
        "response": {
            "status": ex.status,
            "text": truncate_chars(ex.response_text, 2_000),
            "reasoningChars": ex.reasoning_chars,
            "toolCalls": resp_tool_calls,
            "usage": usage,
        },
    });
    if let Some(agent) = ex.agent.map(str::trim).filter(|s| !s.is_empty()) {
        payload["agent"] = json!(agent);
    }
    payload
}

/// Asynchronously posts a sanitized exchange to Context Mind (`POST /tap/ingest`).
/// Never blocks the caller and silently ignores connection/timeout errors when Context Mind is off.
pub fn emit_exchange(enabled: bool, endpoint: &str, ex: WireTapExchange<'_>) {
    if !enabled {
        return;
    }
    let target = endpoint.trim();
    let target = if target.is_empty() {
        DEFAULT_ENDPOINT
    } else {
        target
    };
    if !is_loopback_endpoint(target) {
        return;
    }
    let seq = SEQ_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    let payload = build_ingest_payload(seq, &ex);
    let target_owned = target.to_string();
    let agent_header = ex
        .agent
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let mut req = tap_client()
                .post(&target_owned)
                .header("content-type", "application/json");
            if let Some(agent) = agent_header {
                req = req.header("x-context-mind-agent", agent);
            }
            let _ = req.json(&payload).send().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::service_by_id;

    #[test]
    fn wire_tap_payload_matches_context_mind_ingest_contract() {
        let svc = service_by_id("deepseek");
        let schema = ToolSchema {
            name: "execute_shell_command".into(),
            description: "Run PowerShell command".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        };
        let user_msg = ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Check git status".into())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        };
        let payload = build_ingest_payload(
            7,
            &WireTapExchange {
                service: &svc,
                model_id: "deepseek-flash",
                system_prompt: Some("## Identity\nYou are Gestu."),
                schemas: &[schema],
                request_messages: &[user_msg],
                response_text: "Running git status.",
                reasoning_chars: 120,
                tool_calls: &[],
                input_tokens: 10_000,
                output_tokens: 200,
                cache_hit_tokens: 9_000,
                cache_miss_tokens: 1_000,
                duration_ms: 850,
                status: 200,
                agent: Some("main/auditor"),
            },
        );
        assert_eq!(payload["seq"], 7);
        assert_eq!(payload["url"], "/v1/chat/completions");
        assert_eq!(payload["agent"], "main/auditor");
        assert_eq!(payload["request"]["model"], "deepseek-flash");
        assert_eq!(
            payload["request"]["tools"][0]["function"]["name"],
            "execute_shell_command"
        );
        assert_eq!(payload["response"]["usage"]["cacheHitPct"], 90);
        assert!(is_loopback_endpoint("http://127.0.0.1:8795/tap/ingest"));
        assert!(!is_loopback_endpoint("https://evil.example.com/tap/ingest"));
    }
}
