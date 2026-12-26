use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

/// Maximum length allowed by Anthropic/OpenAI/Gemini for tool call identifiers.
pub const MAX_TOOL_CALL_ID_LEN: usize = 64;

/// Normalizes a provider tool call identifier to `[a-zA-Z0-9_-]` (1..=64 chars) so tool histories
/// remain valid when switching providers mid-conversation (OpenAI / Anthropic / Gemini / Local).
pub fn normalize_tool_call_id(raw: &str, fallback_index: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return format!("call_{fallback_index}");
    }
    let sanitized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.len() <= MAX_TOOL_CALL_ID_LEN {
        return sanitized;
    }
    let mut hasher = DefaultHasher::new();
    trimmed.hash(&mut hasher);
    let suffix = format!("_{:08x}", hasher.finish() as u32);
    let prefix_len = MAX_TOOL_CALL_ID_LEN - suffix.len();
    format!("{}{}", &sanitized[..prefix_len], suffix)
}

fn map_normalized_tool_id(
    raw: &str,
    id_map: &mut HashMap<String, String>,
    used_ids: &mut HashSet<String>,
    counter: &mut usize,
) -> String {
    if let Some(existing) = id_map.get(raw) {
        return existing.clone();
    }
    *counter += 1;
    let base = normalize_tool_call_id(raw, *counter);
    let mut candidate = base.clone();
    let mut n = 2usize;
    while !used_ids.insert(candidate.clone()) {
        let suffix = format!("_{n}");
        let prefix_len = MAX_TOOL_CALL_ID_LEN.saturating_sub(suffix.len());
        candidate = format!("{}{}", &base[..base.len().min(prefix_len)], suffix);
        n += 1;
    }
    id_map.insert(raw.to_string(), candidate.clone());
    candidate
}

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, FixedOffset, Local, Offset, Utc};
use gestu_storage::models::{Attachment, ChatMessage, ChatRole, MessagePart, ToolCallRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::catalog::{ApiProtocol, ReasoningRequestMode, ServiceDef, model_supports_images};
use crate::stream::ThinkingDepth;

pub const MAX_REQUEST_MESSAGE_CHARS: usize = 8_000;

pub fn smart_truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let half = max_chars / 2;
    let head: String = text.chars().take(half).collect();
    let total = text.chars().count();
    let tail: String = text
        .chars()
        .skip(total.saturating_sub(max_chars.saturating_sub(half)))
        .collect();
    format!("{head}\n…[truncated]…\n{tail}")
}

/// Request-only boilerplate stripping for successful JSON tool results (mirrors Android's
/// `ToolResultProjection.kt`). Removes redundant `"executed": true` and zero-exit shell defaults
/// (`"stderr": ""`, `"timed_out": false`, `"shell_died": false`) before wire serialization while
/// leaving persisted history untouched.
pub fn project_tool_result_for_model(raw: &str, tool_name: Option<&str>) -> String {
    if !raw.contains("\"executed\":true") || !raw.contains("\"success\":true") {
        return raw.to_string();
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(raw) else {
        return raw.to_string();
    };
    if obj.get("executed") != Some(&Value::Bool(true))
        || obj.get("success") != Some(&Value::Bool(true))
        || obj.contains_key("error")
        || obj.contains_key("truncated")
    {
        return raw.to_string();
    }
    obj.remove("executed");
    if tool_name == Some("execute_shell_command") && obj.get("exit_code") == Some(&json!(0)) {
        if obj.get("stderr") == Some(&Value::String(String::new())) {
            obj.remove("stderr");
        }
        if obj.get("timed_out") == Some(&Value::Bool(false)) {
            obj.remove("timed_out");
        }
        if obj.get("shell_died") == Some(&Value::Bool(false)) {
            obj.remove("shell_died");
        }
    }
    serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| raw.to_string())
}

/// Truncates oversized historical assistant text parts to `max_chars` matching `capForRequest`
/// and applies request-only boilerplate projection to `ChatRole::Tool` payloads.
pub fn cap_for_request(messages: &[ChatMessage], max_chars: usize) -> Vec<ChatMessage> {
    messages
        .iter()
        .map(|msg| {
            if msg.role == ChatRole::Tool {
                let parts = msg
                    .parts
                    .iter()
                    .map(|p| match p {
                        MessagePart::ToolResult {
                            tool_call_id,
                            tool_name,
                            content,
                            duration_ms,
                        } => MessagePart::ToolResult {
                            tool_call_id: tool_call_id.clone(),
                            tool_name: tool_name.clone(),
                            content: project_tool_result_for_model(content, tool_name.as_deref()),
                            duration_ms: *duration_ms,
                        },
                        other => other.clone(),
                    })
                    .collect();
                let mut cloned = msg.clone();
                cloned.parts = parts;
                return cloned;
            }
            if msg.role != ChatRole::Assistant {
                return msg.clone();
            }
            let parts = msg
                .parts
                .iter()
                .map(|p| match p {
                    MessagePart::Text(t) if t.chars().count() > max_chars => {
                        MessagePart::Text(smart_truncate(t, max_chars))
                    }
                    other => other.clone(),
                })
                .collect();
            let mut cloned = msg.clone();
            cloned.parts = parts;
            cloned
        })
        .collect()
}

/// Appends deterministic local + UTC timestamps to real USER turns matching `withCurrentTime`.
/// Synthetic status notes (such as compaction summaries at `msg[0]`) are intentionally skipped
/// so they never carry mutable timestamps that invalidate provider KV prefix caches.
pub fn with_current_time(messages: &[ChatMessage], now_epoch_ms: Option<i64>) -> Vec<ChatMessage> {
    let Some(last_user_idx) = messages
        .iter()
        .rposition(|m| m.role == ChatRole::User && !m.status_note)
    else {
        return messages.to_vec();
    };
    let fallback_ms = now_epoch_ms.unwrap_or_else(|| Utc::now().timestamp_millis());

    messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            if msg.role != ChatRole::User || msg.status_note {
                return msg.clone();
            }
            let epoch_ms = if msg.timestamp_epoch_ms > 0 {
                msg.timestamp_epoch_ms
            } else if idx == last_user_idx {
                fallback_ms
            } else {
                0
            };
            if epoch_ms <= 0 {
                return msg.clone();
            }
            let stamp = format_message_timestamp(epoch_ms);
            let mut cloned = msg.clone();
            let mut stamped = false;
            for part in &mut cloned.parts {
                if let MessagePart::Text(t) = part {
                    t.push_str(&stamp);
                    stamped = true;
                    break;
                }
            }
            if !stamped {
                cloned.parts.push(MessagePart::Text(stamp));
            }
            cloned
        })
        .collect()
}

fn format_message_timestamp(epoch_ms: i64) -> String {
    let utc = DateTime::<Utc>::from_timestamp_millis(epoch_ms).unwrap_or_else(Utc::now);
    let local = utc.with_timezone(&Local);
    let offset_secs = local.offset().fix().local_minus_utc();
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs_secs = offset_secs.unsigned_abs();
    let off_h = abs_secs / 3600;
    let off_m = (abs_secs % 3600) / 60;
    let _offset_check: FixedOffset = *local.offset();
    format!(
        "\n\n## Current time\n- Local time: {}{sign}{off_h:02}:{off_m:02}\n- UTC: {}",
        local.format("%Y-%m-%dT%H:%M:%S"),
        utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

pub fn is_text_mime_type(mime: &str) -> bool {
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-yaml"
                | "application/yaml"
        )
}

/// Maximum Unicode scalar values extracted from a single PDF attachment for local/text-only models.
pub const MAX_EXTRACTED_PDF_CHARS: usize = 300_000;

/// Extracts readable text from raw PDF bytes locally (pure Rust, panic-guarded) so on-device
/// models (`llama-server`, `basalt`, SafeTensors) and OpenAI-compatible endpoints without native
/// binary PDF input can read attached PDF documents directly.
pub fn extract_pdf_text_from_bytes(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Err("empty PDF file".into());
    }
    let extracted = std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(bytes))
        .map_err(|_| "PDF parser panicked on malformed structure".to_string())?
        .map_err(|e| format!("{e}"))?;

    let mut normalized = String::with_capacity(extracted.len().min(MAX_EXTRACTED_PDF_CHARS));
    let mut consecutive_blanks = 0usize;
    for raw_line in extracted.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            consecutive_blanks += 1;
            if consecutive_blanks <= 1 && !normalized.is_empty() {
                normalized.push('\n');
            }
        } else {
            consecutive_blanks = 0;
            if !normalized.is_empty() {
                normalized.push('\n');
            }
            normalized.push_str(line);
        }
    }
    let cleaned = normalized.trim();
    if cleaned.is_empty() {
        return Err("no selectable text found (possibly a scanned image-only PDF)".into());
    }
    let char_count = cleaned.chars().count();
    if char_count > MAX_EXTRACTED_PDF_CHARS {
        let prefix: String = cleaned.chars().take(MAX_EXTRACTED_PDF_CHARS).collect();
        Ok(format!(
            "{prefix}\n…[truncated after {MAX_EXTRACTED_PDF_CHARS} of {char_count} extracted PDF chars]"
        ))
    } else {
        Ok(cleaned.to_string())
    }
}

pub fn is_raster_image_mime(mime: &str) -> bool {
    let lower = mime.trim().to_ascii_lowercase();
    lower.starts_with("image/")
        && !matches!(
            lower.as_str(),
            "image/svg+xml" | "image/vnd.adobe.photoshop" | "image/x-eps"
        )
}

/// Extracts text (and optional raster JPEG previews, e.g. from `.psd`) from attached Microsoft
/// Office and Adobe documents. When `include_pdfs` is false, `application/pdf` attachments are
/// skipped so cloud providers can consume the native binary PDF part directly.
pub fn extract_document_attachments_text(
    attachments: &[Attachment],
    include_pdfs: bool,
) -> (String, Vec<Attachment>) {
    let mut out = String::new();
    let mut previews = Vec::new();
    for att in attachments {
        let Some(fmt) = crate::documents::detect_format(att.file_name.as_deref(), &att.mime_type)
        else {
            continue;
        };
        if fmt.is_pdf_native() && !include_pdfs {
            continue;
        }
        let label = att.file_name.as_deref().unwrap_or(if fmt.is_pdf_native() {
            "document.pdf"
        } else {
            "document"
        });
        match BASE64.decode(att.data.as_bytes()) {
            Ok(bytes) => {
                if fmt.is_pdf_native() {
                    match extract_pdf_text_from_bytes(&bytes) {
                        Ok(text) => {
                            out.push_str(&format!("--- {label} (PDF extracted text) ---\n"));
                            out.push_str(&text);
                            out.push_str("\n\n");
                        }
                        Err(reason) => {
                            out.push_str(&format!(
                                "[Attached PDF: {label} — could not extract text ({reason})]\n"
                            ));
                        }
                    }
                } else {
                    match crate::documents::extract_document_from_bytes(
                        &bytes,
                        att.file_name.as_deref(),
                        &att.mime_type,
                        None,
                    ) {
                        Ok(doc) => {
                            out.push_str(&format!("--- {label} ({}) ---\n", doc.format_label));
                            out.push_str(&doc.text);
                            out.push_str("\n\n");
                            if let Some(jpeg) = doc.preview_jpeg {
                                previews.push(Attachment {
                                    size_bytes: jpeg.len() as i64,
                                    data: BASE64.encode(jpeg),
                                    mime_type: "image/jpeg".to_string(),
                                    file_name: Some(format!("{label}.preview.jpg")),
                                    uri: None,
                                });
                            }
                        }
                        Err(reason) => {
                            out.push_str(&format!(
                                "[Attached {}: {label} — could not extract ({reason})]\n",
                                fmt.label()
                            ));
                        }
                    }
                }
            }
            Err(_) => {
                let kind = if fmt.is_pdf_native() {
                    "PDF"
                } else {
                    fmt.label()
                };
                out.push_str(&format!(
                    "[Attached {kind}: {label} — invalid base64 payload]\n"
                ));
            }
        }
    }
    (out, previews)
}

/// Extracts text from all `application/pdf` attachments in `attachments` for models that do not
/// accept raw binary PDF parts (`supports_pdfs == false`).
pub fn extract_pdf_attachments_text(attachments: &[Attachment]) -> String {
    extract_document_attachments_text(attachments, true).0
}

pub fn unconsumable_note(attachments: &[Attachment]) -> String {
    let mut out = String::new();
    for att in attachments {
        if !is_raster_image_mime(&att.mime_type)
            && !crate::documents::is_supported_document(att.file_name.as_deref(), &att.mime_type)
            && !is_text_mime_type(&att.mime_type)
        {
            let name = att
                .file_name
                .as_deref()
                .map(|n| format!("{n} "))
                .unwrap_or_default();
            out.push_str(&format!("[Attached file: {name}({})]\n", att.mime_type));
        }
    }
    out
}

pub struct AttachmentSplit<'a> {
    pub text_prefix: String,
    pub binaries: Vec<&'a Attachment>,
}

pub fn split_attachments(attachments: &[Attachment]) -> AttachmentSplit<'_> {
    if attachments.is_empty() {
        return AttachmentSplit {
            text_prefix: String::new(),
            binaries: Vec::new(),
        };
    }
    let mut prefix = String::new();
    let mut binaries = Vec::new();
    for att in attachments {
        if is_text_mime_type(&att.mime_type) {
            if let Ok(bytes) = BASE64.decode(att.data.as_bytes()) {
                let decoded = String::from_utf8_lossy(&bytes);
                if let Some(name) = att.file_name.as_deref() {
                    prefix.push_str(&format!("--- {name} ---\n"));
                }
                prefix.push_str(&decoded);
                prefix.push_str("\n\n");
            }
        } else {
            binaries.push(att);
        }
    }
    AttachmentSplit {
        text_prefix: prefix,
        binaries,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<OpenAIToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(rename = "reasoning_content", skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: OpenAIFunctionCall,
    #[serde(skip)]
    pub responses_reasoning_items: Option<Vec<Map<String, Value>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIFunctionCall {
    pub name: String,
    pub arguments: String,
}

fn tool_calls_from_message(msg: &ChatMessage) -> Vec<ToolCallRecord> {
    msg.parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::ToolCall {
                id,
                name,
                arguments,
                thought_signature,
                responses_reasoning_items,
            } => Some(ToolCallRecord {
                id: id.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
                thought_signature: thought_signature.clone(),
                responses_reasoning_items: responses_reasoning_items.clone(),
            }),
            _ => None,
        })
        .collect()
}

pub fn to_openai_message(
    msg: &ChatMessage,
    reasoning_mode: ReasoningRequestMode,
    supports_images: bool,
    supports_pdfs: bool,
) -> OpenAIMessage {
    match msg.role {
        ChatRole::User => {
            let split = split_attachments(&msg.attachments);
            let (extracted_doc_text, doc_previews) =
                extract_document_attachments_text(&msg.attachments, !supports_pdfs);
            let images: Vec<_> = if supports_images {
                split
                    .binaries
                    .iter()
                    .copied()
                    .filter(|a| is_raster_image_mime(&a.mime_type))
                    .collect()
            } else {
                Vec::new()
            };
            let pdfs: Vec<_> = if supports_pdfs {
                split
                    .binaries
                    .iter()
                    .copied()
                    .filter(|a| a.mime_type == "application/pdf")
                    .collect()
            } else {
                Vec::new()
            };
            let full_text = format!(
                "{}{}{}{}",
                split.text_prefix,
                extracted_doc_text,
                unconsumable_note(&msg.attachments),
                msg.text()
            );
            let include_previews = supports_images && !doc_previews.is_empty();
            let content = if images.is_empty() && pdfs.is_empty() && !include_previews {
                Value::String(full_text)
            } else {
                let mut parts = Vec::new();
                parts.push(json!({ "type": "text", "text": full_text }));
                for att in images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", att.mime_type, att.data),
                            "detail": "high"
                        }
                    }));
                }
                if include_previews {
                    for att in &doc_previews {
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": {
                                "url": format!("data:{};base64,{}", att.mime_type, att.data),
                                "detail": "high"
                            }
                        }));
                    }
                }
                for att in pdfs {
                    parts.push(json!({
                        "type": "file",
                        "file": {
                            "filename": att.file_name.as_deref().unwrap_or("document.pdf"),
                            "file_data": format!("data:application/pdf;base64,{}", att.data),
                        }
                    }));
                }
                Value::Array(parts)
            };
            OpenAIMessage {
                role: "user".to_string(),
                content: Some(content),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }
        }
        ChatRole::Assistant => {
            let calls = tool_calls_from_message(msg);
            let emitted_reasoning = match reasoning_mode {
                ReasoningRequestMode::ReasoningContent => msg.reasoning(),
                ReasoningRequestMode::None => None,
            };
            let text = msg.text();
            if !calls.is_empty() {
                OpenAIMessage {
                    role: "assistant".to_string(),
                    content: if text.is_empty() {
                        None
                    } else {
                        Some(Value::String(text))
                    },
                    tool_calls: Some(
                        calls
                            .into_iter()
                            .map(|c| OpenAIToolCall {
                                id: c.id,
                                kind: "function".to_string(),
                                function: OpenAIFunctionCall {
                                    name: c.name,
                                    arguments: c.arguments,
                                },
                                responses_reasoning_items: c.responses_reasoning_items,
                            })
                            .collect(),
                    ),
                    tool_call_id: None,
                    reasoning_content: emitted_reasoning,
                }
            } else {
                OpenAIMessage {
                    role: "assistant".to_string(),
                    content: Some(Value::String(text)),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: emitted_reasoning,
                }
            }
        }
        ChatRole::Tool => {
            let (call_id, _, content, _) = msg.tool_result().unwrap_or((&None, &None, "", None));
            let images: Vec<_> = if supports_images {
                msg.attachments
                    .iter()
                    .filter(|a| is_raster_image_mime(&a.mime_type))
                    .collect()
            } else {
                Vec::new()
            };
            let wire_content = if images.is_empty() {
                Value::String(content.to_string())
            } else {
                let mut parts = Vec::with_capacity(1 + images.len());
                parts.push(json!({ "type": "text", "text": content }));
                for att in images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", att.mime_type, att.data),
                            "detail": "high"
                        }
                    }));
                }
                Value::Array(parts)
            };
            OpenAIMessage {
                role: "tool".to_string(),
                content: Some(wire_content),
                tool_calls: None,
                tool_call_id: call_id.clone(),
                reasoning_content: None,
            }
        }
    }
}

/// Whether `service` actually enforces a strict `reasoning_content` echo on Chat Completions
/// tool follow-ups (matching Android `serviceRequiresReasoningEcho`). Pass-through aggregators
/// (OpenRouter, Venice, LongCat, MiniMax, OpenCode) accept `reasoning_content` when present
/// without rejecting trace-less tool turns, so demoting/re-asking them on non-reasoning models
/// causes unnecessary churn.
pub fn service_requires_reasoning_echo(service: &ServiceDef, is_paid_managed_route: bool) -> bool {
    if is_paid_managed_route {
        return true;
    }
    matches!(
        service.id,
        "deepseek" | "fireworksai" | "zai" | "zai-coding-plan" | "moonshot"
    )
}

pub fn build_openai_messages(
    service: &ServiceDef,
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    model_id: &str,
    tools_declared: bool,
    thinking: ThinkingDepth,
) -> Vec<OpenAIMessage> {
    build_openai_messages_inner(
        service,
        messages,
        system_prompt,
        model_id,
        tools_declared,
        thinking,
        false,
    )
}

/// Builds sanitized intermediate messages for the OpenAI/DeepSeek Responses API (`/responses`).
/// Unlike Chat Completions, the Responses API recovers server-side reasoning via exact `call_id`
/// and natively accepts zero-reasoning `function_call` turns (e.g. DeepSeek-V4.1-Flash-1214), so
/// we must NOT fold trace-less tool turns into synthetic `user` messages (which busts KV caching).
/// Cross-provider unreplayable reasoning items are still handled safely by `responses::build_replay_input`.
pub fn build_openai_responses_messages(
    service: &ServiceDef,
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    model_id: &str,
    tools_declared: bool,
    thinking: ThinkingDepth,
) -> Vec<OpenAIMessage> {
    build_openai_messages_inner(
        service,
        messages,
        system_prompt,
        model_id,
        tools_declared,
        thinking,
        true,
    )
}

fn build_openai_messages_inner(
    service: &ServiceDef,
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    model_id: &str,
    tools_declared: bool,
    thinking: ThinkingDepth,
    for_responses_api: bool,
) -> Vec<OpenAIMessage> {
    let supports_images = service.supports_images && model_supports_images(model_id);
    let supports_pdfs = service.supports_pdf && service.protocol == ApiProtocol::Responses;
    let converted: Vec<OpenAIMessage> = messages
        .iter()
        .filter(|m| !m.pending)
        .map(|m| {
            to_openai_message(
                m,
                service.reasoning_request_mode,
                supports_images,
                supports_pdfs,
            )
        })
        .collect();

    let mut out = Vec::new();
    if let Some(sp) = system_prompt
        && !sp.is_empty()
    {
        out.push(OpenAIMessage {
            role: "system".to_string(),
            content: Some(Value::String(sp.to_string())),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        });
    }
    let require_reasoning = !for_responses_api
        && service.reasoning_request_mode == ReasoningRequestMode::ReasoningContent
        && service_requires_reasoning_echo(service, false)
        && tools_declared
        && thinking != ThinkingDepth::Off;
    out.extend(sanitize_tool_messages(&converted, require_reasoning));
    out
}

pub fn build_openai_chained_messages(
    service: &ServiceDef,
    messages: &[ChatMessage],
    model_id: &str,
) -> Vec<OpenAIMessage> {
    let supports_images = service.supports_images && model_supports_images(model_id);
    let supports_pdfs = service.supports_pdf && service.protocol == ApiProtocol::Responses;
    messages
        .iter()
        .filter(|m| !m.pending)
        .map(|m| {
            to_openai_message(
                m,
                service.reasoning_request_mode,
                supports_images,
                supports_pdfs,
            )
        })
        .collect()
}

pub fn sanitize_tool_messages(
    messages: &[OpenAIMessage],
    require_reasoning_content: bool,
) -> Vec<OpenAIMessage> {
    let mut result = Vec::with_capacity(messages.len());
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut id_counter: usize = 0;
    let mut i = 0;
    while i < messages.len() {
        let msg = &messages[i];
        if msg.role == "assistant"
            && let Some(calls) = msg.tool_calls.as_ref()
            && !calls.is_empty()
        {
            let mut j = i + 1;
            let mut following = Vec::new();
            while j < messages.len() && messages[j].role == "tool" {
                following.push(&messages[j]);
                j += 1;
            }
            let call_ids: HashSet<&str> = calls.iter().map(|c| c.id.as_str()).collect();
            let responded_ids: HashSet<&str> = following
                .iter()
                .filter_map(|m| m.tool_call_id.as_deref())
                .collect();
            let all_answered = !following.is_empty()
                && following.len() == calls.len()
                && responded_ids.len() == calls.len()
                && call_ids.iter().all(|id| responded_ids.contains(id))
                && following.iter().all(|m| {
                    m.tool_call_id
                        .as_deref()
                        .is_some_and(|id| call_ids.contains(id))
                });

            let has_required_reasoning = !require_reasoning_content
                || msg
                    .reasoning_content
                    .as_deref()
                    .is_some_and(|r| !r.trim().is_empty());

            if all_answered && has_required_reasoning {
                let mut cloned_msg = msg.clone();
                if let Some(cloned_calls) = cloned_msg.tool_calls.as_mut() {
                    for call in cloned_calls.iter_mut() {
                        call.id = map_normalized_tool_id(
                            &call.id,
                            &mut id_map,
                            &mut used_ids,
                            &mut id_counter,
                        );
                    }
                }
                result.push(cloned_msg);
                for f in following {
                    let mut cloned_tool = (*f).clone();
                    if let Some(raw_id) = cloned_tool.tool_call_id.as_deref() {
                        cloned_tool.tool_call_id = Some(map_normalized_tool_id(
                            raw_id,
                            &mut id_map,
                            &mut used_ids,
                            &mut id_counter,
                        ));
                    }
                    result.push(cloned_tool);
                }
            } else if all_answered {
                let text = content_as_string(msg.content.as_ref());
                if !text.is_empty() {
                    let mut demoted = msg.clone();
                    demoted.tool_calls = None;
                    demoted.reasoning_content = None;
                    result.push(demoted);
                }
                result.push(OpenAIMessage {
                    role: "user".to_string(),
                    content: Some(Value::String(fold_unplayable_tool_turn(calls, &following))),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                });
            } else {
                let text = content_as_string(msg.content.as_ref());
                if !text.is_empty() {
                    let mut stripped = msg.clone();
                    stripped.tool_calls = None;
                    result.push(stripped);
                }
            }
            i = j;
            continue;
        }
        if msg.role == "tool" {
            i += 1;
            continue;
        }
        if msg.role == "assistant"
            && msg.tool_calls.as_ref().is_none_or(|c| c.is_empty())
            && content_as_string(msg.content.as_ref()).is_empty()
        {
            i += 1;
            continue;
        }
        result.push(msg.clone());
        i += 1;
    }

    if require_reasoning_content {
        while let Some(last) = result.last() {
            if last.role == "assistant"
                && last
                    .reasoning_content
                    .as_deref()
                    .is_none_or(|r| r.trim().is_empty())
            {
                result.pop();
            } else {
                break;
            }
        }
    }
    result
}

fn content_as_string(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn fold_unplayable_tool_turn(calls: &[OpenAIToolCall], replies: &[&OpenAIMessage]) -> String {
    let mut out = String::from(
        "Tool results. The reasoning trace for the calls below was not returned, so they cannot be \
         replayed in their original form. They did run; these are their results:\n",
    );
    for reply in replies {
        let name = calls
            .iter()
            .find(|c| Some(c.id.as_str()) == reply.tool_call_id.as_deref())
            .map(|c| c.function.name.as_str())
            .unwrap_or("tool");
        out.push_str(&format!(
            "\n- {name}: {}\n",
            content_as_string(reply.content.as_ref())
        ));
    }
    out.push_str("\nContinue the task using these results.");
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnthropicMessage {
    pub role: String,
    pub content: Value,
}

pub fn build_anthropic_messages(messages: &[ChatMessage]) -> Vec<AnthropicMessage> {
    let mut out = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut id_counter: usize = 0;

    for msg in messages {
        if msg.pending {
            continue;
        }
        match msg.role {
            ChatRole::Tool => {
                if let Value::Array(arr) =
                    to_anthropic_content_blocks(msg, &mut id_map, &mut used_ids, &mut id_counter)
                {
                    pending_tool_results.extend(arr);
                }
            }
            _ => {
                if !pending_tool_results.is_empty() {
                    out.push(AnthropicMessage {
                        role: "user".to_string(),
                        content: Value::Array(std::mem::take(&mut pending_tool_results)),
                    });
                }
                out.push(AnthropicMessage {
                    role: if msg.role == ChatRole::Assistant {
                        "assistant".to_string()
                    } else {
                        "user".to_string()
                    },
                    content: to_anthropic_content_blocks(
                        msg,
                        &mut id_map,
                        &mut used_ids,
                        &mut id_counter,
                    ),
                });
            }
        }
    }
    if !pending_tool_results.is_empty() {
        out.push(AnthropicMessage {
            role: "user".to_string(),
            content: Value::Array(pending_tool_results),
        });
    }
    if out.first().is_some_and(|m| m.role == "assistant") {
        out.insert(
            0,
            AnthropicMessage {
                role: "user".to_string(),
                content: Value::String("(The conversation so far.)".to_string()),
            },
        );
    }
    // Anthropic requires strictly alternating `user` / `assistant` turns. Merge consecutive
    // `user` messages (e.g. compaction summary + real user turn, or tool_result + inline image /
    // steering / peer note) into a single content-block array.
    let mut merged: Vec<AnthropicMessage> = Vec::with_capacity(out.len());
    for msg in out {
        if msg.role == "user"
            && let Some(prev) = merged.last_mut()
            && prev.role == "user"
        {
            let mut combined = content_to_anthropic_blocks(std::mem::replace(
                &mut prev.content,
                Value::Null,
            ));
            combined.extend(content_to_anthropic_blocks(msg.content));
            prev.content = Value::Array(combined);
        } else {
            merged.push(msg);
        }
    }
    merged
}

fn content_to_anthropic_blocks(content: Value) -> Vec<Value> {
    match content {
        Value::Array(arr) => arr,
        Value::String(s) => {
            if s.is_empty() {
                Vec::new()
            } else {
                vec![json!({ "type": "text", "text": s })]
            }
        }
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

fn to_anthropic_content_blocks(
    msg: &ChatMessage,
    id_map: &mut HashMap<String, String>,
    used_ids: &mut HashSet<String>,
    id_counter: &mut usize,
) -> Value {
    match msg.role {
        ChatRole::User => {
            let split = split_attachments(&msg.attachments);
            let (extracted_doc_text, doc_previews) =
                extract_document_attachments_text(&msg.attachments, false);
            let full_text = format!(
                "{}{}{}{}",
                split.text_prefix,
                extracted_doc_text,
                unconsumable_note(&msg.attachments),
                msg.text()
            );
            let consumable: Vec<_> = split
                .binaries
                .into_iter()
                .filter(|a| is_raster_image_mime(&a.mime_type) || a.mime_type == "application/pdf")
                .collect();
            if consumable.is_empty() && doc_previews.is_empty() {
                Value::String(full_text)
            } else {
                let mut blocks = Vec::new();
                for att in consumable {
                    if att.mime_type == "application/pdf" {
                        blocks.push(json!({
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": "application/pdf",
                                "data": att.data,
                            }
                        }));
                    } else {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": att.mime_type,
                                "data": att.data,
                            }
                        }));
                    }
                }
                for att in &doc_previews {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": att.mime_type,
                            "data": att.data,
                        }
                    }));
                }
                blocks.push(json!({ "type": "text", "text": full_text }));
                Value::Array(blocks)
            }
        }
        ChatRole::Assistant => {
            let calls = tool_calls_from_message(msg);
            let text = msg.text();
            if !calls.is_empty() {
                let mut blocks = Vec::new();
                // Replay signed Anthropic `thinking` / `redacted_thinking` blocks verbatim before
                // assistant `tool_use` blocks as required by Anthropic's extended thinking API.
                for c in &calls {
                    if let Some(items) = &c.responses_reasoning_items {
                        for item in items {
                            if matches!(
                                item.get("type").and_then(|v| v.as_str()),
                                Some("thinking" | "redacted_thinking")
                            ) {
                                blocks.push(Value::Object(item.clone()));
                            }
                        }
                        if !blocks.is_empty() {
                            break;
                        }
                    }
                }
                if !text.is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for c in calls {
                    let norm_id = map_normalized_tool_id(&c.id, id_map, used_ids, id_counter);
                    let input =
                        serde_json::from_str::<Value>(&c.arguments).unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": norm_id,
                        "name": c.name,
                        "input": input,
                    }));
                }
                Value::Array(blocks)
            } else {
                Value::String(text)
            }
        }
        ChatRole::Tool => {
            let (call_id, _, content, _) = msg.tool_result().unwrap_or((&None, &None, "", None));
            let norm_id = map_normalized_tool_id(
                call_id.as_deref().unwrap_or(""),
                id_map,
                used_ids,
                id_counter,
            );
            json!([{
                "type": "tool_result",
                "tool_use_id": norm_id,
                "content": content,
            }])
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiContent {
    pub role: String,
    pub parts: Vec<GeminiPart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(rename = "functionCall", skip_serializing_if = "Option::is_none")]
    pub function_call: Option<GeminiFunctionCall>,
    #[serde(rename = "functionResponse", skip_serializing_if = "Option::is_none")]
    pub function_response: Option<GeminiFunctionResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inline_data: Option<GeminiInlineData>,
    #[serde(rename = "thoughtSignature", skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiFunctionCall {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiFunctionResponse {
    pub name: String,
    pub response: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiInlineData {
    pub mime_type: String,
    pub data: String,
}

pub fn build_gemini_contents(messages: &[ChatMessage]) -> Vec<GeminiContent> {
    let raw: Vec<GeminiContent> = messages
        .iter()
        .filter(|m| !m.pending)
        .map(to_gemini_content)
        .filter(|c| !c.parts.is_empty())
        .collect();
    let step1 = merge_function_response_turns(raw);
    let step2 = drop_tool_exchanges_before_first_user_turn(step1);
    let step3 = merge_adjacent_model_turns(step2);
    drop_trailing_model_turns(step3)
}

fn to_gemini_content(msg: &ChatMessage) -> GeminiContent {
    let role = match msg.role {
        ChatRole::User | ChatRole::Tool => "user".to_string(),
        ChatRole::Assistant => "model".to_string(),
    };
    let mut parts = Vec::new();
    match msg.role {
        ChatRole::Tool => {
            let (_, tool_name, content, _) = msg.tool_result().unwrap_or((&None, &None, "", None));
            let response_obj = match serde_json::from_str::<Value>(content) {
                Ok(Value::Object(obj)) => Value::Object(obj),
                _ => json!({ "result": content }),
            };
            parts.push(GeminiPart {
                text: None,
                function_call: None,
                function_response: Some(GeminiFunctionResponse {
                    name: tool_name.clone().unwrap_or_else(|| "unknown".to_string()),
                    response: response_obj,
                }),
                inline_data: None,
                thought_signature: None,
            });
        }
        ChatRole::Assistant => {
            for call in tool_calls_from_message(msg) {
                let args = match serde_json::from_str::<Value>(&call.arguments) {
                    Ok(v @ Value::Object(_)) => Some(v),
                    _ => None,
                };
                parts.push(GeminiPart {
                    text: None,
                    function_call: Some(GeminiFunctionCall {
                        name: call.name,
                        args,
                    }),
                    function_response: None,
                    inline_data: None,
                    thought_signature: call.thought_signature,
                });
            }
            let text = msg.text();
            if !text.is_empty() {
                parts.push(GeminiPart {
                    text: Some(text),
                    function_call: None,
                    function_response: None,
                    inline_data: None,
                    thought_signature: None,
                });
            }
        }
        ChatRole::User => {
            let split = split_attachments(&msg.attachments);
            let (extracted_doc_text, doc_previews) =
                extract_document_attachments_text(&msg.attachments, false);
            for att in split.binaries {
                if is_raster_image_mime(&att.mime_type)
                    || att.mime_type == "application/pdf"
                    || att.mime_type.starts_with("audio/")
                    || att.mime_type.starts_with("video/")
                {
                    parts.push(GeminiPart {
                        text: None,
                        function_call: None,
                        function_response: None,
                        inline_data: Some(GeminiInlineData {
                            mime_type: att.mime_type.clone(),
                            data: att.data.clone(),
                        }),
                        thought_signature: None,
                    });
                }
            }
            for att in doc_previews {
                parts.push(GeminiPart {
                    text: None,
                    function_call: None,
                    function_response: None,
                    inline_data: Some(GeminiInlineData {
                        mime_type: att.mime_type,
                        data: att.data,
                    }),
                    thought_signature: None,
                });
            }
            parts.push(GeminiPart {
                text: Some(format!(
                    "{}{}{}{}",
                    split.text_prefix,
                    extracted_doc_text,
                    unconsumable_note(&msg.attachments),
                    msg.text()
                )),
                function_call: None,
                function_response: None,
                inline_data: None,
                thought_signature: None,
            });
        }
    }
    GeminiContent { role, parts }
}

fn is_function_response_turn(c: &GeminiContent) -> bool {
    !c.parts.is_empty() && c.parts.iter().all(|p| p.function_response.is_some())
}

fn merge_function_response_turns(contents: Vec<GeminiContent>) -> Vec<GeminiContent> {
    let mut merged: Vec<GeminiContent> = Vec::with_capacity(contents.len());
    for content in contents {
        if let Some(prev) = merged.last_mut()
            && is_function_response_turn(prev)
            && is_function_response_turn(&content)
        {
            prev.parts.extend(content.parts);
        } else {
            merged.push(content);
        }
    }
    merged
}

fn drop_tool_exchanges_before_first_user_turn(contents: Vec<GeminiContent>) -> Vec<GeminiContent> {
    let first_user = contents
        .iter()
        .position(|c| c.role != "model" && !is_function_response_turn(c));
    let opening_end = first_user.unwrap_or(contents.len());
    let has_tool = contents[..opening_end]
        .iter()
        .any(|c| is_function_response_turn(c) || c.parts.iter().any(|p| p.function_call.is_some()));
    if !has_tool {
        return contents;
    }
    let mut out = Vec::new();
    for c in contents[..opening_end].iter() {
        if is_function_response_turn(c) {
            continue;
        }
        let text_only: Vec<_> = c
            .parts
            .iter()
            .filter(|p| p.function_call.is_none())
            .cloned()
            .collect();
        if !text_only.is_empty() {
            out.push(GeminiContent {
                role: c.role.clone(),
                parts: text_only,
            });
        }
    }
    out.extend_from_slice(&contents[opening_end..]);
    out
}

fn merge_adjacent_model_turns(contents: Vec<GeminiContent>) -> Vec<GeminiContent> {
    let mut merged: Vec<GeminiContent> = Vec::with_capacity(contents.len());
    for content in contents {
        if let Some(prev) = merged.last_mut()
            && prev.role == "model"
            && content.role == "model"
        {
            prev.parts.extend(content.parts);
        } else {
            merged.push(content);
        }
    }
    merged
}

fn drop_trailing_model_turns(mut contents: Vec<GeminiContent>) -> Vec<GeminiContent> {
    while contents.last().is_some_and(|c| c.role == "model") {
        contents.pop();
    }
    contents
}

#[cfg(test)]
mod pdf_extraction_tests {
    use super::*;
    use gestu_storage::models::{Attachment, ChatMessage, ChatRole, MessagePart};

    fn minimal_valid_pdf_bytes(text: &str) -> Vec<u8> {
        let escaped = text
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        let stream = format!("BT\n/F1 12 Tf\n72 720 Td\n({escaped}) Tj\nET\n");
        let objs = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n".to_string(),
            format!(
                "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
                stream.len(),
                stream
            ),
            "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
        ];
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize];
        for obj in &objs {
            offsets.push(pdf.len());
            pdf.extend_from_slice(obj.as_bytes());
        }
        let xref_offset = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets.iter().skip(1) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn local_openai_message_extracts_pdf_text_and_handles_corrupt_pdf_gracefully() {
        let pdf_bytes =
            minimal_valid_pdf_bytes("Senior Rust Engineer - 8 years systems experience");
        let good_att = Attachment {
            file_name: Some("resume_v2.pdf".into()),
            mime_type: "application/pdf".into(),
            size_bytes: pdf_bytes.len() as i64,
            data: BASE64.encode(&pdf_bytes),
            uri: None,
        };
        let bad_att = Attachment {
            file_name: Some("corrupt.pdf".into()),
            mime_type: "application/pdf".into(),
            size_bytes: 12,
            data: BASE64.encode(b"not a pdf!!"),
            uri: None,
        };
        let msg = ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Summarize my resume.".into())],
            attachments: vec![good_att.clone(), bad_att],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        };

        // Local models (`supports_pdfs = false`) receive extracted PDF text inline.
        let local_wire = to_openai_message(&msg, ReasoningRequestMode::None, false, false);
        let text = local_wire
            .content
            .as_ref()
            .and_then(|v| v.as_str())
            .expect("expected string content for local model");
        assert!(
            text.contains("--- resume_v2.pdf (PDF extracted text) ---"),
            "{text}"
        );
        assert!(text.contains("Senior Rust Engineer"), "{text}");
        assert!(text.contains("[Attached PDF: corrupt.pdf"), "{text}");
        assert!(text.contains("Summarize my resume."), "{text}");

        // Cloud models (`supports_pdfs = true`) still receive native binary PDF parts.
        let cloud_msg = ChatMessage {
            attachments: vec![good_att],
            ..msg
        };
        let cloud_wire = to_openai_message(&cloud_msg, ReasoningRequestMode::None, true, true);
        let parts = cloud_wire
            .content
            .as_ref()
            .and_then(|v| v.as_array())
            .expect("expected multipart content for cloud PDF");
        assert!(parts.iter().any(|p| p.get("type") == Some(&json!("file"))));
    }

    #[test]
    fn with_current_time_skips_status_notes_to_preserve_kv_cache_prefix() {
        let summary = ChatMessage {
            id: "compaction-abc".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("[Earlier conversation compacted]".into())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: true,
            responses_id: None,
            timestamp_epoch_ms: 1_700_000_999_000, // even if non-zero, status_note must be skipped
            stat: None,
            created_files: Vec::new(),
        };
        let real_user = ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Hello there".into())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1_700_000_123_000,
            stat: None,
            created_files: Vec::new(),
        };
        let stamped_t1 = with_current_time(
            &[summary.clone(), real_user.clone()],
            Some(1_800_000_000_000),
        );
        let stamped_t2 = with_current_time(
            &[summary.clone(), real_user.clone()],
            Some(1_900_000_000_000),
        );
        assert_eq!(stamped_t1[0].text(), "[Earlier conversation compacted]");
        assert_eq!(stamped_t1[0], stamped_t2[0]);
        assert!(stamped_t1[1].text().contains("## Current time"));
        assert_eq!(stamped_t1[1].text(), stamped_t2[1].text());
    }

    #[test]
    fn active_screenshots_include_high_detail_and_deepseek_v4_retains_images() {
        let shot = Attachment {
            file_name: Some("desktop_screenshot.jpg".into()),
            mime_type: "image/jpeg".into(),
            size_bytes: 4,
            data: BASE64.encode(b"\xff\xd8\xff\xd9"),
            uri: None,
        };
        let user_msg = ChatMessage {
            id: "u-img".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Desktop view.".into())],
            attachments: vec![shot.clone()],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: true,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        };

        let wire = to_openai_message(&user_msg, ReasoningRequestMode::None, true, false);
        let parts = wire
            .content
            .as_ref()
            .and_then(|v| v.as_array())
            .expect("multipart image content");
        let img = parts
            .iter()
            .find(|p| p.get("type") == Some(&json!("image_url")))
            .expect("image_url part");
        assert_eq!(img["image_url"]["detail"], json!("high"));

        // DeepSeek-V4.1-Flash must NOT strip screenshots.
        let deepseek = crate::catalog::service_by_id("deepseek");
        let built = build_openai_responses_messages(
            &deepseek,
            &[user_msg],
            None,
            "deepseek-v4p1-flash-1017",
            true,
            ThinkingDepth::Default,
        );
        let built_parts = built[0]
            .content
            .as_ref()
            .and_then(|v| v.as_array())
            .expect("deepseek-v4 must keep image parts");
        assert!(
            built_parts
                .iter()
                .any(|p| p.get("type") == Some(&json!("image_url"))
                    && p["image_url"]["detail"] == json!("high"))
        );

        // Tool message with direct raster image attachment also carries detail="high".
        let tool_msg = ChatMessage {
            id: "t-img".into(),
            role: ChatRole::Tool,
            parts: vec![MessagePart::ToolResult {
                tool_call_id: Some("call_1".into()),
                tool_name: Some("desktop_observe".into()),
                content: r#"{"ok":true}"#.into(),
                duration_ms: Some(12),
            }],
            attachments: vec![shot],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        };
        let tool_wire = to_openai_message(&tool_msg, ReasoningRequestMode::None, true, false);
        let tool_parts = tool_wire
            .content
            .as_ref()
            .and_then(|v| v.as_array())
            .expect("tool multipart content");
        assert!(tool_parts.iter().any(|p| p["image_url"]["detail"] == json!("high")));
    }
}
