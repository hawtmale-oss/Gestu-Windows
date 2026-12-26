use std::collections::{HashMap, HashSet, VecDeque};

use gestu_storage::models::{ChatMessage, ChatRole, MessagePart};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::catalog::ServiceDef;
use crate::local_llama::DEFAULT_CONTEXT_TOKENS;
use crate::stream::{ServiceCredentials, ToolSchema};

/// Token density for structured JSON, tool definitions, code, and technical output.
/// Calibrated against BPE measurements (~3.14-3.41 ch/tok across OpenAI/Claude/Gemini) with a ~5-12% safety margin.
pub const STRUCTURED_CHARS_PER_TOKEN: f64 = 3.0;

/// Token density for natural language prose and conversational turn text.
/// Calibrated against BPE measurements (~3.84-4.10 ch/tok) with a ~5% safety margin.
pub const PROSE_CHARS_PER_TOKEN: f64 = 3.8;

/// Headroom reserved for local model output + thinking tokens (for 32K `n_ctx`, leaves ~24K prompt budget).
pub const LOCAL_OUTPUT_RESERVE_TOKENS: usize = 8_192;
pub const REMOTE_OUTPUT_RESERVE_TOKENS: usize = 1_024;

/// Estimated token cost per image attachment (projector tokens are independent of text length).
pub const IMAGE_TOKEN_ESTIMATE: usize = 1_100;

/// Proactive compaction threshold for managed/input-capped routes (80%).
pub const MANAGED_COMPACTION_THRESHOLD: f64 = 0.80;

/// Compaction threshold for local GGUF / on-device inference (85%).
pub const LOCAL_COMPACTION_THRESHOLD: f64 = 0.85;

/// Aggressive prior-iteration tool-result pruning threshold for local models (65% of effective local budget).
pub const LOCAL_TOOL_PRUNE_THRESHOLD: f64 = 0.65;

/// Compaction threshold for general remote providers (87%).
pub const REMOTE_COMPACTION_THRESHOLD: f64 = 0.87;

/// Fraction of available input budget kept after compaction (40%, matching Android/KMP).
/// Because rewriting message `[0]` invalidates the KV prefix once, retaining 40% minimizes the
/// uncached prefill rebuild cost and maximizes uninterrupted cache-hit runway until the next compaction.
pub const CONTEXT_RETENTION_RATIO: f64 = 0.40;

/// Number of recent user exchanges kept verbatim when compacting history.
pub const COMPACTION_KEEP_RECENT: usize = 4;

/// Max Unicode scalar values kept per historic tool result during soft pruning.
pub const HISTORIC_TOOL_RESULT_MAX_CHARS: usize = 500;

/// Max Unicode scalar values kept per prior-iteration tool output in local turns once prompt
/// usage exceeds [`LOCAL_TOOL_PRUNE_THRESHOLD`] (65% of local context budget).
pub const LOCAL_PRIOR_TOOL_RESULT_MAX_CHARS: usize = 400;

/// Per-tool-result character caps for local turns so verbose web/read outputs never blow `n_ctx`.
pub const LOCAL_TOOL_RESULT_MAX_CHARS: usize = 6_000;
pub const LOCAL_TOOL_RESULT_MULTI_ITER_MAX_CHARS: usize = 3_500;
/// Native compact `browser_*` tools already return a dense, viewport-prioritized page digest
/// (~2.5-4.5K chars). Keep their multi-iteration cap high enough that numbered `[N]` interactive
/// elements are never sliced out mid-navigation.
pub const LOCAL_BROWSER_TOOL_RESULT_MAX_CHARS: usize = 8_000;
pub const LOCAL_BROWSER_TOOL_RESULT_MULTI_ITER_MAX_CHARS: usize = 6_400;
pub const LOCAL_VERBOSE_TOOL_RESULT_MAX_CHARS: usize = 3_500;
pub const LOCAL_VERBOSE_TOOL_RESULT_MULTI_ITER_MAX_CHARS: usize = 2_000;

/// Emergency context-overflow compaction tool-output character limits.
pub const OVERFLOW_PRIOR_TOOL_MAX_CHARS: usize = 240;
pub const OVERFLOW_LATEST_TOOL_MAX_CHARS: usize = 1_200;
pub const OVERFLOW_MIN_TOOL_MAX_CHARS: usize = 200;

/// Max Unicode scalar values kept per tool output when building a compaction digest.
pub const COMPACTION_TRANSCRIPT_TOOL_MAX_CHARS: usize = 1_500;

/// 1-line note appended to tool results or synthetic screenshot messages when a prior tool
/// screenshot attachment is stripped to save context.
pub const STALE_SCREENSHOT_OMITTED_NOTE: &str =
    "[Prior screenshot omitted to save context; re-observe if needed]";

/// Minimum character length for a desktop observation JSON tool result to be compacted when stale.
pub const DESKTOP_PAYLOAD_PRUNE_MIN_CHARS: usize = 700;

/// Number of recent tool screenshots and desktop JSON payloads retained at a turn boundary.
pub const TURN_BOUNDARY_DESKTOP_KEEP_IMAGES: usize = 2;
pub const TURN_BOUNDARY_DESKTOP_KEEP_PAYLOADS: usize = 2;

/// Rare long-turn checkpoint threshold (only triggers once >= 16 tool screenshots accumulate in
/// context, pruning down to 4 images / 4 payloads so KV-cache prefix stays >93% warm).
pub const LONG_TURN_DESKTOP_IMAGE_CHECKPOINT: usize = 16;
pub const LONG_TURN_DESKTOP_KEEP_IMAGES: usize = 4;
pub const LONG_TURN_DESKTOP_KEEP_PAYLOADS: usize = 4;

/// Resolved economics- and context-rot-aware compaction policy for one turn
/// (mirrors `CompactionPolicy.kt`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactionPolicy {
    pub trigger_tokens: usize,
    pub target_tokens: usize,
    pub min_shrink_ratio: f64,
    pub tier_label: &'static str,
}

/// Rolling prior-history bounds for interactive messages typed into a heartbeat log chat
/// (mirrors `HeartbeatChatWindow.kt`).
pub const HEARTBEAT_CHAT_PRIOR_MESSAGES: usize = 20;
pub const HEARTBEAT_CHAT_PRIOR_CHARS: usize = 32_000;

/// Heading and cap for cache-safe per-turn Story Notes injection (mirrors `StoryContext.kt`).
pub const STORY_CONTEXT_HEADING: &str = "## Story so far";
pub const MAX_STORY_CONTEXT_CHARS: usize = 2_500;

fn opens_inside_tool_exchange(msg: &ChatMessage) -> bool {
    msg.role == ChatRole::Tool
        || msg
            .parts
            .iter()
            .any(|p| matches!(p, MessagePart::ToolCall { .. }))
}

fn estimated_heartbeat_request_chars(msg: &ChatMessage) -> usize {
    let parts_chars: usize = msg
        .parts
        .iter()
        .map(|p| match p {
            MessagePart::Text(t) | MessagePart::Reasoning(t) => t.len(),
            MessagePart::ToolCall {
                name, arguments, ..
            } => name.len() + arguments.len(),
            MessagePart::ToolResult { content, .. } => content.len(),
        })
        .sum();
    let att_chars: usize = msg.attachments.iter().map(|a| a.data.len()).sum();
    parts_chars + att_chars
}

/// Computes the starting index for a heartbeat chat request window: keeps the trailing user turn
/// whole, at most `max_prior_messages` / `max_prior_chars` before it, and advances past any
/// orphaned tool call/result rows so strict providers never 400.
pub fn heartbeat_chat_window_start(
    history: &[ChatMessage],
    max_prior_messages: usize,
    max_prior_chars: usize,
) -> usize {
    let turn_start = history
        .iter()
        .rposition(|m| m.role != ChatRole::User)
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut start = turn_start.saturating_sub(max_prior_messages);
    let mut chars: usize = history[start..turn_start]
        .iter()
        .map(estimated_heartbeat_request_chars)
        .sum();

    while start < turn_start && opens_inside_tool_exchange(&history[start]) {
        chars = chars.saturating_sub(estimated_heartbeat_request_chars(&history[start]));
        start += 1;
    }
    while start < turn_start && chars > max_prior_chars {
        chars = chars.saturating_sub(estimated_heartbeat_request_chars(&history[start]));
        start += 1;
        while start < turn_start && opens_inside_tool_exchange(&history[start]) {
            chars = chars.saturating_sub(estimated_heartbeat_request_chars(&history[start]));
            start += 1;
        }
    }
    start
}

/// Returns the ID of the first retained message in a heartbeat chat window, or `None` when the
/// entire history fits.
pub fn heartbeat_chat_window_floor_id(history: &[ChatMessage]) -> Option<String> {
    let start = heartbeat_chat_window_start(
        history,
        HEARTBEAT_CHAT_PRIOR_MESSAGES,
        HEARTBEAT_CHAT_PRIOR_CHARS,
    );
    (start > 0).then(|| history[start].id.clone())
}

/// Slices `history` starting from `floor_id` (if present and > 0).
pub fn apply_heartbeat_chat_window(
    history: &[ChatMessage],
    floor_id: Option<&str>,
) -> Vec<ChatMessage> {
    let Some(id) = floor_id else {
        return history.to_vec();
    };
    match history.iter().position(|m| m.id == id) {
        Some(idx) if idx > 0 => history[idx..].to_vec(),
        _ => history.to_vec(),
    }
}

/// Routes that chain via `previous_response_id` persist input server-side and must not receive
/// per-turn ephemeral `## Story so far` blocks.
pub fn story_context_allowed_for(service: &ServiceDef) -> bool {
    !service.previous_response_id
}

/// Appends an ephemeral `## Story so far` block to the newest non-pending user message when it
/// carries no binary attachments, keeping all earlier messages byte-identical for KV caching.
pub fn with_story_context(messages: &[ChatMessage], block: Option<&str>) -> Vec<ChatMessage> {
    let Some(block) = block.map(str::trim).filter(|s| !s.is_empty()) else {
        return messages.to_vec();
    };
    let Some(last_idx) = messages.iter().rposition(|m| !m.pending) else {
        return messages.to_vec();
    };
    let last = &messages[last_idx];
    if last.role != ChatRole::User || last.status_note {
        return messages.to_vec();
    }
    if last
        .attachments
        .iter()
        .any(|a| !crate::messages::is_text_mime_type(&a.mime_type))
    {
        return messages.to_vec();
    }
    let mut out = messages.to_vec();
    let msg = &mut out[last_idx];
    if let Some(pos) = msg
        .parts
        .iter()
        .rposition(|p| matches!(p, MessagePart::Text(_)))
    {
        if let MessagePart::Text(ref mut text) = msg.parts[pos] {
            text.push_str("\n\n");
            text.push_str(block);
        }
    } else {
        msg.parts.push(MessagePart::Text(block.to_string()));
    }
    out
}

/// Summary of work performed by [`prune_stale_desktop_history`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DesktopPruneStats {
    pub pruned_images: usize,
    pub pruned_tool_payloads: usize,
    pub saved_chars: usize,
}

/// Returns `true` when `msg` is a synthetic inline tool-screenshot message emitted by the turn
/// engine (`role == User`, `status_note == true`, raster image attachment named
/// `desktop_screenshot.*` or `browser_screenshot.*`). Real user uploads (`status_note == false`)
/// and `fs_read` files always return `false`.
pub fn is_synthetic_tool_screenshot_message(msg: &ChatMessage) -> bool {
    if msg.role != ChatRole::User || !msg.status_note || msg.attachments.is_empty() {
        return false;
    }
    msg.attachments.iter().all(|att| {
        crate::messages::is_raster_image_mime(&att.mime_type)
            && att.file_name.as_deref().is_some_and(|name| {
                let low = name.to_ascii_lowercase();
                low.starts_with("desktop_screenshot.") || low.starts_with("browser_screenshot.")
            })
    })
}

/// Counts raster image attachments belonging to tool results (either attached directly to
/// `ChatRole::Tool` or emitted as synthetic inline tool-screenshot messages). Never counts
/// real `ChatRole::User` uploaded images.
pub fn count_tool_images_in_history(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .map(|msg| {
            if msg.role == ChatRole::Tool || is_synthetic_tool_screenshot_message(msg) {
                msg.attachments
                    .iter()
                    .filter(|att| crate::messages::is_raster_image_mime(&att.mime_type))
                    .count()
            } else {
                0
            }
        })
        .sum()
}

fn strip_omitted_note_suffix(content: &str) -> (&str, bool) {
    let trimmed = content.trim_end();
    if let Some(prefix) = trimmed.strip_suffix(STALE_SCREENSHOT_OMITTED_NOTE) {
        (prefix.trim_end(), true)
    } else {
        (trimmed, false)
    }
}

fn compact_desktop_observation_json(tool_name: Option<&str>, content: &str) -> Option<String> {
    if let Some(name) = tool_name.map(str::trim).filter(|s| !s.is_empty())
        && !name.to_ascii_lowercase().starts_with("desktop_")
    {
        return None;
    }
    let (json_candidate, had_note) = strip_omitted_note_suffix(content);
    if json_candidate.chars().count() <= DESKTOP_PAYLOAD_PRUNE_MIN_CHARS {
        return None;
    }
    let Value::Object(map) = serde_json::from_str::<Value>(json_candidate.trim()).ok()? else {
        return None;
    };
    if map.get("pruned") == Some(&Value::Bool(true)) {
        return None;
    }

    let has_controls = map.get("controls").is_some_and(Value::is_array);
    let has_marks = map.get("marks").is_some_and(Value::is_array);
    let has_marks_legend = map
        .get("marks_legend")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
        && (map.contains_key("frame_id")
            || map.contains_key("mark_count")
            || map.contains_key("window_id"));
    let has_windows = map.get("windows").is_some_and(Value::is_array)
        && (map.contains_key("monitors")
            || map.contains_key("gestu_elevated")
            || map.contains_key("total_matched")
            || map.contains_key("count"));
    let has_apps = map.get("apps").is_some_and(Value::is_array)
        && (map.contains_key("count") || map.contains_key("success"));
    let has_window_screen = map.contains_key("window_id") && map.contains_key("screen_width");

    if !(has_controls
        || has_marks
        || has_marks_legend
        || has_windows
        || has_apps
        || has_window_screen)
    {
        return None;
    }

    let mut summary = serde_json::Map::new();
    if let Some(v) = map.get("success") {
        summary.insert("success".into(), v.clone());
    }
    if let Some(v) = map.get("window_id") {
        summary.insert("window_id".into(), v.clone());
    }
    if let Some(v) = map.get("window_title")
        && v.as_str().is_none_or(|s| !s.is_empty())
    {
        summary.insert("window_title".into(), v.clone());
    } else if let Some(title) = map.get("active_window").and_then(|aw| aw.get("title"))
        && title.as_str().is_none_or(|s| !s.is_empty())
    {
        summary.insert("window_title".into(), title.clone());
    }
    if let Some(v) = map.get("frame_id") {
        summary.insert("frame_id".into(), v.clone());
    }
    if let Some(v) = map.get("control_count") {
        summary.insert("control_count".into(), v.clone());
    } else if let Some(arr) = map.get("controls").and_then(Value::as_array) {
        summary.insert("control_count".into(), json!(arr.len()));
    }
    if let Some(v) = map.get("mark_count") {
        summary.insert("mark_count".into(), v.clone());
    } else if let Some(arr) = map.get("marks").and_then(Value::as_array) {
        summary.insert("mark_count".into(), json!(arr.len()));
    }
    if let Some(v) = map.get("count") {
        summary.insert("count".into(), v.clone());
    } else if let Some(arr) = map.get("windows").and_then(Value::as_array) {
        summary.insert("count".into(), json!(arr.len()));
    } else if let Some(arr) = map.get("apps").and_then(Value::as_array) {
        summary.insert("count".into(), json!(arr.len()));
    }
    summary.insert("pruned".into(), Value::Bool(true));

    let mut compact = Value::Object(summary).to_string();
    if had_note {
        compact.push('\n');
        compact.push_str(STALE_SCREENSHOT_OMITTED_NOTE);
    }
    (compact.chars().count() < content.chars().count()).then_some(compact)
}

/// KV-cache-safe pruner for stale desktop screenshots and large desktop observation JSON blobs.
///
/// Designed to run ONCE at turn boundaries (before iteration 0 of a new user turn) and at rare
/// long-turn checkpoints (never on every iteration mid-turn) so prompt prefixes stay cache-stable
/// across Anthropic, OpenAI, Gemini, DeepSeek, Meta, and local `llama.cpp` KV caches.
///
/// - **Stale tool screenshots**: Keeps the newest `keep_recent_tool_images` raster image
///   attachments belonging to tool results (`ChatRole::Tool` attachments and synthetic inline
///   tool screenshot messages) and strips raster bytes from older ones, appending
///   [`STALE_SCREENSHOT_OMITTED_NOTE`] once. Real `ChatRole::User` uploaded image attachments are
///   NEVER touched.
/// - **Stale verbose desktop JSON blobs**: Keeps the newest `keep_recent_desktop_payloads` large
///   desktop observation JSON tool results (`desktop_ui_tree`, `desktop_observe`,
///   `desktop_list_windows`, `desktop_list_apps`, etc.) and compacts older ones (>700 chars) into
///   a crisp 1-line JSON summary with `"pruned": true`, never corrupting non-desktop tool outputs.
pub fn prune_stale_desktop_history(
    messages: &mut [ChatMessage],
    keep_recent_tool_images: usize,
    keep_recent_desktop_payloads: usize,
) -> DesktopPruneStats {
    let mut stats = DesktopPruneStats::default();
    let mut first_mutated: Option<usize> = None;

    // 1. Identify and compact stale large desktop observation JSON blobs on `ChatRole::Tool`.
    let desktop_payload_candidates: Vec<(usize, String)> = messages
        .iter()
        .enumerate()
        .filter_map(|(idx, msg)| {
            if msg.role != ChatRole::Tool {
                return None;
            }
            let (_, tool_name, content, _) = msg.tool_result()?;
            let compacted = compact_desktop_observation_json(tool_name.as_deref(), content)?;
            Some((idx, compacted))
        })
        .collect();

    if desktop_payload_candidates.len() > keep_recent_desktop_payloads {
        let prune_n = desktop_payload_candidates.len() - keep_recent_desktop_payloads;
        for (idx, compacted) in desktop_payload_candidates.into_iter().take(prune_n) {
            let msg = &mut messages[idx];
            for part in &mut msg.parts {
                if let MessagePart::ToolResult { content, .. } = part {
                    let old_chars = content.chars().count();
                    let new_chars = compacted.chars().count();
                    if new_chars < old_chars {
                        *content = compacted;
                        stats.pruned_tool_payloads += 1;
                        stats.saved_chars += old_chars - new_chars;
                        first_mutated = Some(first_mutated.map_or(idx, |m| m.min(idx)));
                    }
                    break;
                }
            }
        }
    }

    // 2. Identify and strip stale raster image attachments from tool results & synthetic inline
    //    tool screenshots (NEVER touching real `ChatRole::User` uploaded attachments).
    let mut tool_image_slots: Vec<(usize, usize)> = Vec::new();
    for (msg_idx, msg) in messages.iter().enumerate() {
        let eligible = msg.role == ChatRole::Tool || is_synthetic_tool_screenshot_message(msg);
        if !eligible {
            continue;
        }
        for (att_idx, att) in msg.attachments.iter().enumerate() {
            if crate::messages::is_raster_image_mime(&att.mime_type) {
                tool_image_slots.push((msg_idx, att_idx));
            }
        }
    }

    if tool_image_slots.len() > keep_recent_tool_images {
        let prune_n = tool_image_slots.len() - keep_recent_tool_images;
        let mut to_remove_by_msg: HashMap<usize, HashSet<usize>> = HashMap::new();
        for (msg_idx, att_idx) in tool_image_slots.into_iter().take(prune_n) {
            to_remove_by_msg
                .entry(msg_idx)
                .or_default()
                .insert(att_idx);
        }

        let mut affected_indices: Vec<usize> = to_remove_by_msg.keys().copied().collect();
        affected_indices.sort_unstable();

        for msg_idx in affected_indices {
            let remove_set = &to_remove_by_msg[&msg_idx];
            let msg = &mut messages[msg_idx];
            let mut stripped_here = 0usize;
            let mut new_attachments = Vec::with_capacity(msg.attachments.len());
            for (att_idx, att) in msg.attachments.drain(..).enumerate() {
                if remove_set.contains(&att_idx) {
                    stripped_here += 1;
                    stats.pruned_images += 1;
                    stats.saved_chars += att
                        .data
                        .chars()
                        .count()
                        .max(att.size_bytes.max(0) as usize);
                } else {
                    new_attachments.push(att);
                }
            }
            msg.attachments = new_attachments;

            if stripped_here == 0 {
                continue;
            }
            first_mutated = Some(first_mutated.map_or(msg_idx, |m| m.min(msg_idx)));

            if msg.role == ChatRole::Tool {
                let mut noted = false;
                for part in &mut msg.parts {
                    if let MessagePart::ToolResult { content, .. } = part {
                        if !content.contains(STALE_SCREENSHOT_OMITTED_NOTE) {
                            if !content.is_empty() && !content.ends_with('\n') {
                                content.push('\n');
                            }
                            content.push_str(STALE_SCREENSHOT_OMITTED_NOTE);
                        }
                        noted = true;
                        break;
                    }
                }
                if !noted && !msg.text().contains(STALE_SCREENSHOT_OMITTED_NOTE) {
                    msg.parts
                        .push(MessagePart::Text(STALE_SCREENSHOT_OMITTED_NOTE.to_string()));
                }
            } else if msg.attachments.is_empty() {
                let old_text_chars = msg.text().chars().count();
                let new_text_chars = STALE_SCREENSHOT_OMITTED_NOTE.chars().count();
                stats.saved_chars += old_text_chars.saturating_sub(new_text_chars);
                msg.parts = vec![MessagePart::Text(STALE_SCREENSHOT_OMITTED_NOTE.to_string())];
            } else if !msg.text().contains(STALE_SCREENSHOT_OMITTED_NOTE) {
                if let Some(MessagePart::Text(t)) = msg
                    .parts
                    .iter_mut()
                    .find(|p| matches!(p, MessagePart::Text(_)))
                {
                    if !t.is_empty() && !t.ends_with('\n') {
                        t.push('\n');
                    }
                    t.push_str(STALE_SCREENSHOT_OMITTED_NOTE);
                } else {
                    msg.parts
                        .push(MessagePart::Text(STALE_SCREENSHOT_OMITTED_NOTE.to_string()));
                }
            }
        }
    }

    // Clear Responses API chain IDs from the earliest mutated message onward so providers replay
    // the freshly pruned prefix cleanly instead of referencing pre-prune server state.
    if let Some(first) = first_mutated {
        for msg in &mut messages[first..] {
            msg.responses_id = None;
        }
    }

    stats
}

/// Long-turn mid-loop checkpoint helper: returns `None` without mutating `messages` while tool
/// screenshot count is below [`LONG_TURN_DESKTOP_IMAGE_CHECKPOINT`] (`16`), preserving 100%
/// KV-cache prefix hits on normal turns. Once `>= 16` tool screenshots accumulate in a rare
/// marathon turn, prunes once down to `4` screenshots and `4` desktop JSON payloads.
pub fn maybe_checkpoint_desktop_history(
    messages: &mut [ChatMessage],
) -> Option<DesktopPruneStats> {
    if count_tool_images_in_history(messages) < LONG_TURN_DESKTOP_IMAGE_CHECKPOINT {
        return None;
    }
    Some(prune_stale_desktop_history(
        messages,
        LONG_TURN_DESKTOP_KEEP_IMAGES,
        LONG_TURN_DESKTOP_KEEP_PAYLOADS,
    ))
}

const MESSAGE_JSON_OVERHEAD_CHARS: usize = 48;
const DEFAULT_REMOTE_CONTEXT_WINDOW: usize = 128_000;

/// Unicode code-point safe pruner for oversized tool results in conversation history.
pub struct ToolResultPruner;

impl ToolResultPruner {
    /// Truncates `text` to at most `max_chars` Unicode scalar values (`char`s), preserving both
    /// the leading context and trailing lines/errors, never splitting multi-byte UTF-8 sequences.
    pub fn prune_str(text: &str, max_chars: usize) -> String {
        let total_chars = text.chars().count();
        if total_chars <= max_chars {
            return text.to_string();
        }
        if max_chars == 0 {
            return String::new();
        }
        if max_chars <= 32 {
            return text.chars().take(max_chars).collect();
        }

        let head_len = max_chars / 2;
        let tail_len = max_chars.saturating_sub(head_len);
        let omitted = total_chars.saturating_sub(head_len + tail_len);

        let head: String = text.chars().take(head_len).collect();
        let tail: String = text
            .chars()
            .skip(total_chars.saturating_sub(tail_len))
            .collect();
        format!("{head}\n…[pruned {omitted} chars]…\n{tail}")
    }

    /// Returns `true` for native compact `browser_*` tools whose output is already structured
    /// with numbered interactive elements + compact text for local models.
    pub fn is_native_browser_tool(tool_name: &str) -> bool {
        tool_name
            .trim()
            .to_ascii_lowercase()
            .starts_with("browser_")
    }

    /// Returns `true` for high-volume web/read tools whose raw payloads routinely bloat local `n_ctx`.
    pub fn is_verbose_local_tool(tool_name: &str) -> bool {
        let lower = tool_name.trim().to_ascii_lowercase();
        if lower.starts_with("browser_") {
            return false;
        }
        lower == "web_fetch"
            || lower == "read_result"
            || lower == "web_search"
            || lower.contains("fetch")
            || lower.contains("scrape")
            || lower.contains("read_result")
            || lower.contains("web_search")
            || lower.contains("http_get")
            || lower.contains("browse")
    }

    /// Caps an individual tool result payload for local on-device turns (tighter on multi-iteration
    /// turns and for verbose web/read tools such as `web_fetch`, `read_result`, `web_search`).
    pub fn cap_local_tool_result(tool_name: &str, content: &str, iteration: usize) -> String {
        Self::prune_str(content, Self::local_result_limit(tool_name, iteration))
    }

    pub fn local_result_limit(tool_name: &str, iteration: usize) -> usize {
        if Self::is_native_browser_tool(tool_name) {
            if iteration == 0 {
                LOCAL_BROWSER_TOOL_RESULT_MAX_CHARS
            } else {
                LOCAL_BROWSER_TOOL_RESULT_MULTI_ITER_MAX_CHARS
            }
        } else if Self::is_verbose_local_tool(tool_name) {
            if iteration == 0 {
                LOCAL_VERBOSE_TOOL_RESULT_MAX_CHARS
            } else {
                LOCAL_VERBOSE_TOOL_RESULT_MULTI_ITER_MAX_CHARS
            }
        } else if iteration == 0 {
            LOCAL_TOOL_RESULT_MAX_CHARS
        } else {
            LOCAL_TOOL_RESULT_MULTI_ITER_MAX_CHARS
        }
    }

    /// Prunes `MessagePart::ToolResult` payloads in turns strictly older than the last
    /// `keep_recent_user_turns` user messages so active tool outputs remain untouched.
    /// Returns `(updated_messages, number_of_pruned_tool_results)`.
    pub fn prune_historic_tool_results(
        messages: &[ChatMessage],
        keep_recent_user_turns: usize,
        max_chars: usize,
    ) -> (Vec<ChatMessage>, usize) {
        let cutoff_idx = find_recent_user_cutoff(messages, keep_recent_user_turns);
        if cutoff_idx == 0 {
            return (messages.to_vec(), 0);
        }
        Self::prune_tool_results_before(messages, cutoff_idx, max_chars)
    }

    /// Computes the exclusive cutoff index for [`Self::prune_prior_iteration_tool_results`]:
    /// messages at indices `0..cutoff` are eligible for tool-result pruning while the latest
    /// `keep_recent_tool_batches` contiguous tool batches in the active user turn stay verbatim.
    pub fn prior_iteration_cutoff(
        messages: &[ChatMessage],
        keep_recent_tool_batches: usize,
    ) -> usize {
        if keep_recent_tool_batches == 0 {
            return messages.len();
        }

        let last_user_idx = find_recent_user_cutoff(messages, 1);

        // Locate contiguous ChatRole::Tool runs within the active user turn (>= last_user_idx).
        let mut active_batches: Vec<(usize, usize)> = Vec::new();
        let mut idx = last_user_idx;
        while idx < messages.len() {
            if messages[idx].role == ChatRole::Tool {
                let start = idx;
                while idx < messages.len() && messages[idx].role == ChatRole::Tool {
                    idx += 1;
                }
                active_batches.push((start, idx));
            } else {
                idx += 1;
            }
        }

        if active_batches.len() > keep_recent_tool_batches {
            active_batches[active_batches.len() - keep_recent_tool_batches].0
        } else {
            last_user_idx
        }
    }

    /// Prunes BOTH historic tool results (before the latest user turn) AND prior-iteration tool
    /// results within the current user turn, keeping only the last `keep_recent_tool_batches`
    /// contiguous `ChatRole::Tool` batches in the active turn untouched.
    ///
    /// Pass `keep_recent_tool_batches = 0` to prune every tool result in `messages`.
    pub fn prune_prior_iteration_tool_results(
        messages: &[ChatMessage],
        keep_recent_tool_batches: usize,
        max_chars: usize,
    ) -> (Vec<ChatMessage>, usize) {
        let cutoff_idx = Self::prior_iteration_cutoff(messages, keep_recent_tool_batches);
        if cutoff_idx == 0 {
            return (messages.to_vec(), 0);
        }
        Self::prune_tool_results_before(messages, cutoff_idx, max_chars)
    }

    pub fn prune_tool_results_before(
        messages: &[ChatMessage],
        cutoff_idx: usize,
        max_chars: usize,
    ) -> (Vec<ChatMessage>, usize) {
        let mut pruned_count = 0usize;
        let out = messages
            .iter()
            .enumerate()
            .map(|(idx, msg)| {
                if idx >= cutoff_idx || msg.role != ChatRole::Tool {
                    return msg.clone();
                }
                let mut changed = false;
                let new_parts: Vec<MessagePart> = msg
                    .parts
                    .iter()
                    .map(|part| match part {
                        MessagePart::ToolResult {
                            tool_call_id,
                            tool_name,
                            content,
                            duration_ms,
                        } if {
                            let len = content.chars().count();
                            len > max_chars
                                && !(content.contains("…[pruned ") && len <= max_chars + 40)
                        } =>
                        {
                            changed = true;
                            pruned_count += 1;
                            MessagePart::ToolResult {
                                tool_call_id: tool_call_id.clone(),
                                tool_name: tool_name.clone(),
                                content: Self::prune_str(content, max_chars),
                                duration_ms: *duration_ms,
                            }
                        }
                        other => other.clone(),
                    })
                    .collect();
                if changed {
                    let mut cloned = msg.clone();
                    cloned.parts = new_parts;
                    cloned
                } else {
                    msg.clone()
                }
            })
            .collect();

        (out, pruned_count)
    }
}

/// Returns `true` when `msg` is a synthetic compaction summary injected at the head of a
/// compacted request history by [`PromptBudgetArbitrator`].
pub fn is_compaction_summary_message(msg: &ChatMessage) -> bool {
    msg.role == ChatRole::User && msg.status_note && msg.id.starts_with("compaction-")
}

/// Non-destructive, persisted compaction boundary for a conversation.
///
/// Full scrollback remains intact in `conversations.db`, while subsequent LLM requests slice
/// from `first_kept_msg_id`, deterministically replay Stage-1 tool-result pruning up through
/// `pruned_through_msg_id`, and prepend `summary_message` (when present) at index 0. Keeping
/// this boundary fixed across turns prevents per-turn re-compaction AND keeps the prompt prefix
/// byte-identical for provider KV caching.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CompactionCheckpoint {
    /// ID of the first real message from full conversation history retained verbatim.
    pub first_kept_msg_id: String,
    /// Deterministic synthetic summary prepended before `first_kept_msg_id` (when Stage 2 or
    /// overflow compaction dropped earlier turns). Always has `timestamp_epoch_ms == 0` and
    /// `status_note == true` so `with_current_time` never mutates it and breaks KV caches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_message: Option<ChatMessage>,
    /// Inclusive ID of the last real message whose `ChatRole::Tool` results were pruned to
    /// `tool_max_chars`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned_through_msg_id: Option<String>,
    /// Character cap applied to pruned `ChatRole::Tool` results through `pruned_through_msg_id`.
    pub tool_max_chars: usize,
    /// Optional inclusive ID up through which non-essential assistant reasoning was stripped
    /// (populated by emergency context-overflow compaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_reasoning_through_msg_id: Option<String>,
    /// Effective context window this checkpoint was computed for.
    pub ctx_window: usize,
    /// Whether this checkpoint was computed for a local/on-device endpoint.
    #[serde(default)]
    pub is_local: bool,
}

impl CompactionCheckpoint {
    /// Reconstructs the compacted request history from the full persisted conversation history.
    /// Returns `None` if any anchor message ID is missing (e.g., after edit/rewind/delete),
    /// signaling the caller to discard the stale checkpoint and fall back to full history.
    pub fn apply(&self, full_history: &[ChatMessage]) -> Option<Vec<ChatMessage>> {
        let start_idx = full_history
            .iter()
            .position(|m| m.id == self.first_kept_msg_id)?;
        let mut kept = full_history[start_idx..].to_vec();

        if let Some(ref strip_id) = self.strip_reasoning_through_msg_id {
            let strip_idx = kept.iter().position(|m| m.id == *strip_id)?;
            let (stripped, _) = strip_non_essential_reasoning(&kept[..=strip_idx], true);
            kept.splice(..=strip_idx, stripped);
        }

        if let Some(ref prune_id) = self.pruned_through_msg_id
            && self.tool_max_chars > 0
        {
            let prune_idx = kept.iter().position(|m| m.id == *prune_id)?;
            let (pruned, _) = ToolResultPruner::prune_tool_results_before(
                &kept,
                prune_idx + 1,
                self.tool_max_chars,
            );
            kept = pruned;
        }

        if let Some(mut summary) = self.summary_message.clone() {
            summary.timestamp_epoch_ms = 0;
            summary.status_note = true;
            let mut out = Vec::with_capacity(1 + kept.len());
            out.push(summary);
            out.extend(kept);
            Some(out)
        } else {
            Some(kept)
        }
    }
}

/// Input payload for upgrading a deterministic Stage-2 compaction summary into a structured
/// 4-section LLM summary while bounding transcript size so summarization never overflows.
#[derive(Debug, Clone)]
pub struct CompactionSummaryInput {
    pub dropped_transcript: String,
    pub prior_summary: Option<String>,
    pub max_summary_chars: usize,
}

/// Result of running context budgeting & compaction before an LLM request.
#[derive(Debug, Clone)]
pub struct CompactionResult {
    pub messages: Vec<ChatMessage>,
    pub system_prompt: Option<String>,
    pub estimated_tokens_before: usize,
    pub estimated_tokens_after: usize,
    pub pruned_tool_results: usize,
    pub dropped_messages: usize,
    pub compacted: bool,
    pub checkpoint: Option<CompactionCheckpoint>,
    pub llm_summary_input: Option<CompactionSummaryInput>,
}

/// Returns true for Claude models that support a 1M-token context window.
pub fn is_claude_1m_model(base_model: &str) -> bool {
    let m = base_model.trim().to_ascii_lowercase();
    let base = m.rsplit('/').next().unwrap_or(&m);
    if base.contains("haiku") || base.starts_with("claude-3") {
        return false;
    }
    base.starts_with("claude-sonnet-4")
        || base.starts_with("claude-opus-4-6")
        || base.starts_with("claude-opus-4.6")
        || base.starts_with("claude-opus-4-7")
        || base.starts_with("claude-opus-4.7")
        || base.starts_with("claude-sonnet-5")
        || base.starts_with("claude-opus-5")
        || base.starts_with("claude-fable")
}

/// Builds the 4-section structured LLM compaction prompt mirroring Android/Apple's anti-amnesia
/// checkpoint schema, tuned for both general chat and coding workspaces.
pub fn build_structured_compaction_prompt(input: &CompactionSummaryInput) -> String {
    let max_chars = input.max_summary_chars.max(400);
    let mut prompt = format!(
        "Summarize the earlier conversation into a concise, high-signal checkpoint (maximum {max_chars} characters) so work can continue seamlessly without losing exact state.\n\
         Preserve exact file paths, symbol names, git branches, commands run, test outcomes, IDs, numbers, and errors.\n\
         Do NOT fabricate anything that is not in the transcript.\n\
         Use EXACTLY these four Markdown sections:\n\n\
         ## Active Facts, Goals & Workspace State\n\
         ## Superseded / Cancelled Decisions\n\
         ## Open Tasks, IDs, Paths & Numbers\n\
         ## Pending Follow-Ups & Next Steps\n\n"
    );
    if let Some(prior) = input
        .prior_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prompt.push_str("Prior checkpoint to fold in and update (supersede outdated items):\n");
        prompt.push_str(prior);
        prompt.push_str("\n\n");
    }
    prompt.push_str("Earlier conversation transcript to summarize:\n");
    prompt.push_str(&input.dropped_transcript);
    prompt
}

/// Replaces the deterministic Stage-2 summary in `result.messages[0]` and
/// `result.checkpoint.summary_message` with an upgraded LLM summary while preserving the stable
/// `compaction-*` ID, `status_note = true`, and `timestamp_epoch_ms = 0` KV-cache invariants.
pub fn apply_upgraded_summary(result: &mut CompactionResult, llm_summary: String) {
    let trimmed = llm_summary.trim();
    if trimmed.is_empty() {
        return;
    }
    let max_chars = result
        .llm_summary_input
        .as_ref()
        .map(|i| i.max_summary_chars)
        .unwrap_or(7_800);
    let header = "[Earlier conversation compacted — structured checkpoint]\n";
    let body = ToolResultPruner::prune_str(trimmed, max_chars.saturating_sub(header.len()));
    let formatted = format!("{header}{body}");

    if let Some(first) = result.messages.first_mut()
        && is_compaction_summary_message(first)
    {
        first.parts = vec![MessagePart::Text(formatted.clone())];
        first.timestamp_epoch_ms = 0;
        first.status_note = true;
    } else {
        return;
    }

    if let Some(cp) = result.checkpoint.as_mut()
        && let Some(sum_msg) = cp.summary_message.as_mut()
    {
        sum_msg.parts = vec![MessagePart::Text(formatted)];
        sum_msg.timestamp_epoch_ms = 0;
        sum_msg.status_note = true;
    }

    let prompt_tokens = result
        .system_prompt
        .as_deref()
        .map(|p| PromptBudgetArbitrator::estimate_tokens(p, false))
        .unwrap_or(0);
    result.estimated_tokens_after =
        prompt_tokens + PromptBudgetArbitrator::estimate_history_tokens(&result.messages);
}

/// Arbitrates prompt context budgets across on-device (local GGUF) and remote providers,
/// matching `PromptBudgetArbitrator.kt` and `ChatTurnEngine.kt`.
pub struct PromptBudgetArbitrator;

impl PromptBudgetArbitrator {
    /// Estimates token count using Unicode character count and content-aware density.
    pub fn estimate_tokens(text: &str, is_structured: bool) -> usize {
        if text.is_empty() {
            return 0;
        }
        let chars = text.chars().count() as f64;
        let ratio = if is_structured {
            STRUCTURED_CHARS_PER_TOKEN
        } else {
            PROSE_CHARS_PER_TOKEN
        };
        (chars / ratio).ceil() as usize
    }

    /// Estimates tokens for mixed prose/markdown text without penalizing an entire message
    /// at `STRUCTURED_CHARS_PER_TOKEN` just because it contains a fenced code block.
    pub fn estimate_mixed_text_tokens(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        let trimmed = text.trim_start();
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            return Self::estimate_tokens(text, true);
        }
        if !text.contains("```") {
            return Self::estimate_tokens(text, false);
        }
        let mut prose_chars = 0usize;
        let mut structured_chars = 0usize;
        for (idx, segment) in text.split("```").enumerate() {
            if idx > 0 {
                structured_chars += 3;
            }
            if idx % 2 == 1 {
                structured_chars += segment.chars().count();
            } else {
                prose_chars += segment.chars().count();
            }
        }
        let est = (prose_chars as f64) / PROSE_CHARS_PER_TOKEN
            + (structured_chars as f64) / STRUCTURED_CHARS_PER_TOKEN;
        est.ceil() as usize
    }

    /// Estimates tokens occupied by a single `ChatMessage` (text, reasoning, tool calls/results,
    /// image attachments, and wire JSON framing).
    pub fn estimate_message_tokens(msg: &ChatMessage) -> usize {
        Self::estimate_message_tokens_with_reasoning(msg, true)
    }

    fn estimate_message_tokens_with_reasoning(msg: &ChatMessage, include_reasoning: bool) -> usize {
        let mut tokens = Self::estimate_tokens(&" ".repeat(MESSAGE_JSON_OVERHEAD_CHARS), true);
        for part in &msg.parts {
            match part {
                MessagePart::Text(t) => {
                    tokens += Self::estimate_mixed_text_tokens(t);
                }
                MessagePart::Reasoning(r) => {
                    if include_reasoning {
                        tokens += Self::estimate_tokens(r, false);
                    }
                }
                MessagePart::ToolCall {
                    name, arguments, ..
                } => {
                    tokens += Self::estimate_tokens(name, true);
                    tokens += Self::estimate_tokens(arguments, true);
                }
                MessagePart::ToolResult {
                    tool_name, content, ..
                } => {
                    if let Some(n) = tool_name {
                        tokens += Self::estimate_tokens(n, true);
                    }
                    tokens += Self::estimate_tokens(content, true);
                }
            }
        }
        let image_count = msg
            .attachments
            .iter()
            .filter(|a| a.mime_type.to_ascii_lowercase().starts_with("image/"))
            .count();
        let text_att_chars: usize = msg
            .attachments
            .iter()
            .filter(|a| !a.mime_type.to_ascii_lowercase().starts_with("image/"))
            .map(|a| a.size_bytes.max(0) as usize)
            .sum();
        tokens += image_count * IMAGE_TOKEN_ESTIMATE;
        if text_att_chars > 0 {
            tokens += ((text_att_chars as f64) / PROSE_CHARS_PER_TOKEN).ceil() as usize;
        }
        tokens
    }

    fn estimate_history_tokens(messages: &[ChatMessage]) -> usize {
        // Prior completed turns never replay `MessagePart::Reasoning` on the wire; only count
        // reasoning tokens inside the active user turn (where intra-turn tool loops may replay).
        let active_user_start = find_recent_user_cutoff(messages, 1);
        messages
            .iter()
            .enumerate()
            .map(|(idx, m)| {
                Self::estimate_message_tokens_with_reasoning(m, idx >= active_user_start)
            })
            .sum()
    }

    /// Estimates tokens occupied by tool schema declarations.
    pub fn estimate_tool_schemas_tokens(tools: &[ToolSchema]) -> usize {
        if tools.is_empty() {
            return 0;
        }
        let total_chars: usize = tools
            .iter()
            .map(|t| {
                t.name.chars().count()
                    + t.description.chars().count()
                    + t.parameters.to_string().chars().count()
                    + 48
            })
            .sum();
        ((total_chars as f64) / STRUCTURED_CHARS_PER_TOKEN).ceil() as usize
    }

    /// Resolves the effective context window in tokens for a provider + model.
    pub fn resolve_context_window(
        service: &ServiceDef,
        credentials: &ServiceCredentials,
        local_context_tokens: Option<u32>,
    ) -> usize {
        if service.is_on_device {
            return local_context_tokens
                .filter(|&n| n > 0)
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_CONTEXT_TOKENS as usize);
        }
        if crate::catalog::is_local_endpoint(service, credentials) {
            return DEFAULT_CONTEXT_TOKENS as usize;
        }
        let m = credentials.model_id.trim().to_ascii_lowercase();
        let base = m.rsplit('/').next().unwrap_or(&m);
        if credentials.is_free_managed_route
            || base == "gestu-free-flash"
            || base == "gestu-lite-flash"
        {
            return 596_000;
        }
        if credentials.is_managed_route
            || base == "gestu-pro-flash"
            || base == crate::pro::ULTRA_MANAGED_MODEL_ALIAS
        {
            return 1_000_000;
        }
        // BYOK users always get their model's full native context window (up to 1M / 2M);
        // no artificial BYOK input-token caps are applied.
        if base.starts_with("grok-4-fast") {
            2_000_000
        } else if base.contains("gemini")
            || base.contains("deepseek")
            || service.id == "deepseek"
            || base.starts_with("gpt-4.1")
            || base.starts_with("kimi-k3")
            || base.starts_with("minimax-m3")
            || base.starts_with("minimax-m1")
            || base.starts_with("glm-4-long")
            || base.starts_with("qwen-plus")
            || base.starts_with("qwen-turbo")
            || base.starts_with("qwen3-coder-plus")
            || base.starts_with("qwen3.5-plus")
            || base.starts_with("qwen3.7-max")
            || base.starts_with("qwen3.8-max")
            || base.starts_with("llama-4-scout")
            || base.starts_with("llama-4-maverick")
            || base.starts_with("muse-ember")
            || base.starts_with("muse-wonder")
            || base.starts_with("muse-spark")
            || base.starts_with("muse-glimmer-1.5")
            || service.id == "meta"
            || base.starts_with("nova-premier")
        {
            1_000_000
        } else if base.starts_with("grok-4.5")
            || base.starts_with("grok-4.6")
            || base.starts_with("grok-4.7")
            || base.starts_with("grok-4-5")
            || base.starts_with("grok-4-6")
            || base.starts_with("grok-4-7")
        {
            500_000
        } else if base.contains("gpt-5") || base.contains("gpt-6") {
            400_000
        } else if base.starts_with("nova-pro") || base.starts_with("nova-lite") {
            300_000
        } else if base.starts_with("grok-4")
            || base.starts_with("kimi-k2.5")
            || base.starts_with("kimi-k2.6")
            || base.starts_with("kimi-k2-6")
            || base.starts_with("kimi-k2-thinking")
            || base.starts_with("kimi-k2-0905")
            || base.starts_with("qwen3-coder")
            || base.starts_with("mistral-large-3")
            || base.starts_with("codestral")
            || base.starts_with("command-a")
            || base.starts_with("jamba")
        {
            256_000
        } else if is_claude_1m_model(base) {
            1_000_000
        } else if base.contains("claude")
            || service.id == "anthropic"
            || base.starts_with("glm-5")
            || base.starts_with("glm-4.6")
            || base.starts_with("kimi-k2")
            || base.starts_with("kimi-k1.5")
            || base.starts_with("minimax-m2")
            || base.starts_with("sonar-pro")
        {
            200_000
        } else if base.starts_with("muse-glimmer") {
            131_072
        } else {
            DEFAULT_REMOTE_CONTEXT_WINDOW
        }
    }

    /// Returns the proactive compaction trigger threshold (80% managed, 85% local, 87% remote BYOK).
    pub fn compaction_threshold_for(service: &ServiceDef, credentials: &ServiceCredentials) -> f64 {
        if credentials.is_managed_route || credentials.is_free_managed_route {
            MANAGED_COMPACTION_THRESHOLD
        } else if crate::catalog::is_local_endpoint(service, credentials) {
            LOCAL_COMPACTION_THRESHOLD
        } else {
            REMOTE_COMPACTION_THRESHOLD
        }
    }

    /// Resolves the economics- and context-rot-aware compaction policy for one turn, matching
    /// Android's `resolveCompactionPolicy` (`CompactionPolicy.kt`).
    pub fn resolve_compaction_policy(
        service: &ServiceDef,
        credentials: &ServiceCredentials,
        context_window: usize,
        is_local: bool,
        mode: gestu_storage::settings::CompactionMode,
    ) -> CompactionPolicy {
        use gestu_storage::settings::CompactionMode;

        let safe_window = context_window.max(1_024);
        let effective_local_budget = Self::effective_input_budget(safe_window, true);
        if is_local || safe_window <= 64_000 {
            let trigger = ((effective_local_budget as f64) * LOCAL_COMPACTION_THRESHOLD)
                .floor()
                .max(512.0) as usize;
            let target = ((trigger as f64) * CONTEXT_RETENTION_RATIO)
                .floor()
                .max(256.0) as usize;
            return CompactionPolicy {
                trigger_tokens: trigger,
                target_tokens: target,
                min_shrink_ratio: 0.20,
                tier_label: "local",
            };
        }

        let is_managed = credentials.is_managed_route || credentials.is_free_managed_route;
        let managed_free = credentials.is_free_managed_route
            || credentials
                .model_id
                .trim()
                .eq_ignore_ascii_case("gestu-free-flash");
        let base_hard_max = ((safe_window as f64) * REMOTE_COMPACTION_THRESHOLD).floor() as usize;
        let hard_max_trigger = if managed_free {
            base_hard_max.min(128_000)
        } else {
            base_hard_max
        };

        if mode != CompactionMode::Auto {
            let raw_trigger = match mode {
                CompactionMode::CacheFirst => {
                    800_000usize.min(((safe_window as f64) * 0.80).floor() as usize)
                }
                CompactionMode::Balanced => {
                    400_000usize.min(((safe_window as f64) * 0.60).floor() as usize)
                }
                CompactionMode::Aggressive => {
                    100_000usize.min(((safe_window as f64) * 0.55).floor() as usize)
                }
                CompactionMode::Auto => hard_max_trigger,
            };
            let trigger = raw_trigger.min(hard_max_trigger).max(8_192);
            let target = ((trigger as f64) * CONTEXT_RETENTION_RATIO)
                .floor()
                .max(4_096.0) as usize;
            let tier_label = match mode {
                CompactionMode::CacheFirst => "override_cache_first",
                CompactionMode::Balanced => "override_balanced",
                CompactionMode::Aggressive => "override_aggressive",
                CompactionMode::Auto => "auto",
            };
            return CompactionPolicy {
                trigger_tokens: trigger,
                target_tokens: target,
                min_shrink_ratio: 0.25,
                tier_label,
            };
        }

        if managed_free {
            let trigger = hard_max_trigger.min(((safe_window as f64) * 0.65).floor() as usize);
            return CompactionPolicy {
                trigger_tokens: trigger,
                target_tokens: ((trigger as f64) * CONTEXT_RETENTION_RATIO).floor() as usize,
                min_shrink_ratio: 0.25,
                tier_label: "managed_free",
            };
        }

        let m = credentials.model_id.trim().to_ascii_lowercase();
        let discount_ratio = crate::pricing::cache_discount_ratio(service.id, &credentials.model_id);
        let is_high_cache_cheap_big_window = safe_window >= 500_000
            && (is_managed
                || discount_ratio >= 10.0
                || m.contains("deepseek-flash")
                || m.contains("deepseek-v4")
                || m.contains("muse-ember")
                || m.contains("muse-wonder")
                || m.contains("minimax-m4")
                || (m.contains("gemini") && m.contains("flash")));
        if is_high_cache_cheap_big_window {
            let trigger = 650_000usize
                .min(((safe_window as f64) * 0.65).floor() as usize)
                .min(hard_max_trigger);
            return CompactionPolicy {
                trigger_tokens: trigger,
                target_tokens: ((trigger as f64) * CONTEXT_RETENTION_RATIO).floor() as usize,
                min_shrink_ratio: 0.25,
                tier_label: if is_managed {
                    "managed_pro"
                } else {
                    "byok_cheap_cache_1m"
                },
            };
        }

        if safe_window >= 500_000 {
            let trigger = 500_000usize
                .min(((safe_window as f64) * 0.55).floor() as usize)
                .min(hard_max_trigger);
            return CompactionPolicy {
                trigger_tokens: trigger,
                target_tokens: ((trigger as f64) * CONTEXT_RETENTION_RATIO).floor() as usize,
                min_shrink_ratio: 0.25,
                tier_label: "byok_large_window",
            };
        }

        let trigger = 150_000usize
            .min(((safe_window as f64) * 0.75).floor() as usize)
            .min(hard_max_trigger);
        CompactionPolicy {
            trigger_tokens: trigger,
            target_tokens: ((trigger as f64) * CONTEXT_RETENTION_RATIO).floor() as usize,
            min_shrink_ratio: 0.25,
            tier_label: "byok_standard_cloud",
        }
    }

    /// Runs progressive pruning & compaction governed by an explicit [`CompactionPolicy`].
    pub fn compact_history_with_policy(
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
        context_window: usize,
        policy: CompactionPolicy,
        is_local: bool,
    ) -> CompactionResult {
        let available_input = Self::effective_input_budget(context_window, is_local);
        let trigger_tokens = policy.trigger_tokens.min(available_input).max(512);
        let retention_target = policy.target_tokens.min(trigger_tokens).max(256);
        Self::compact_history_with_budgets(
            messages,
            system_prompt,
            tools,
            context_window,
            available_input,
            trigger_tokens,
            retention_target,
            is_local,
        )
    }

    /// Computes the effective prompt input token budget after reserving output/thinking headroom.
    /// For local models at default `n_ctx = 32_768`, reserves `8_192` tokens (>= 6,000 headroom),
    /// yielding a `24_576`-token (~76K char) effective prompt budget.
    pub fn effective_input_budget(context_window: usize, is_local: bool) -> usize {
        let window = context_window.max(1_024);
        let reserve = if is_local {
            LOCAL_OUTPUT_RESERVE_TOKENS.min(window / 4)
        } else {
            REMOTE_OUTPUT_RESERVE_TOKENS.min(window / 4)
        };
        window.saturating_sub(reserve).max(512)
    }

    /// Checks whether `messages` + `system_prompt` + `tools` exceed `threshold_ratio` of the
    /// available input window (`context_window - reserve`) and applies progressive pruning and
    /// history compaction so requests never overflow model context.
    ///
    /// When `is_local == true`, also triggers proactive prior-iteration tool-result pruning
    /// (to [`LOCAL_PRIOR_TOOL_RESULT_MAX_CHARS`] = 400 chars) as soon as estimated prompt tokens
    /// exceed [`LOCAL_TOOL_PRUNE_THRESHOLD`] (65% of effective local context budget).
    pub fn compact_history_if_needed(
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
        context_window: usize,
        threshold_ratio: f64,
        is_local: bool,
    ) -> CompactionResult {
        let available_input = Self::effective_input_budget(context_window, is_local);
        let trigger_tokens = ((available_input as f64) * threshold_ratio.clamp(0.5, 0.98)) as usize;
        let retention_target = ((available_input as f64) * CONTEXT_RETENTION_RATIO) as usize;
        Self::compact_history_with_budgets(
            messages,
            system_prompt,
            tools,
            context_window,
            available_input,
            trigger_tokens,
            retention_target,
            is_local,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compact_history_with_budgets(
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
        context_window: usize,
        available_input: usize,
        trigger_tokens: usize,
        retention_target: usize,
        is_local: bool,
    ) -> CompactionResult {
        let local_prune_trigger = ((available_input as f64) * LOCAL_TOOL_PRUNE_THRESHOLD) as usize;

        // `build_chat_system_prompt` is the single source of truth for prompt shape (never strip
        // sections post-hoc inside compaction).
        let effective_prompt = system_prompt.map(ToString::to_string);
        let prompt_tokens = effective_prompt
            .as_deref()
            .map(|p| Self::estimate_tokens(p, false))
            .unwrap_or(0);
        let tool_tokens = Self::estimate_tool_schemas_tokens(tools);
        let overhead_tokens = prompt_tokens + tool_tokens;

        let history_tokens_before = Self::estimate_history_tokens(messages);
        let total_before = overhead_tokens + history_tokens_before;

        let early_threshold = if is_local {
            local_prune_trigger.min(trigger_tokens)
        } else {
            trigger_tokens
        };

        if total_before <= early_threshold {
            return CompactionResult {
                messages: messages.to_vec(),
                system_prompt: effective_prompt,
                estimated_tokens_before: total_before,
                estimated_tokens_after: total_before,
                pruned_tool_results: 0,
                dropped_messages: 0,
                compacted: false,
                checkpoint: None,
                llm_summary_input: None,
            };
        }

        // Stage 1: prune historic AND prior-iteration tool outputs first without dropping turns.
        let tool_max_chars = if is_local {
            LOCAL_PRIOR_TOOL_RESULT_MAX_CHARS
        } else {
            HISTORIC_TOOL_RESULT_MAX_CHARS
        };
        let stage1_cutoff_idx = ToolResultPruner::prior_iteration_cutoff(messages, 1);
        let stage1_pruned_through_id =
            (stage1_cutoff_idx > 0).then(|| messages[stage1_cutoff_idx - 1].id.clone());
        let (pruned_msgs, mut pruned_count) = if stage1_cutoff_idx == 0 {
            (messages.to_vec(), 0)
        } else {
            ToolResultPruner::prune_tool_results_before(messages, stage1_cutoff_idx, tool_max_chars)
        };
        let stage1_checkpoint = if pruned_count > 0 {
            let (existing_summary, real_slice) = if pruned_msgs
                .first()
                .is_some_and(is_compaction_summary_message)
            {
                (Some(pruned_msgs[0].clone()), &pruned_msgs[1..])
            } else {
                (None, pruned_msgs.as_slice())
            };
            real_slice.first().map(|first_real| {
                let pruned_through = stage1_pruned_through_id
                    .as_ref()
                    .filter(|id| real_slice.iter().any(|m| m.id == **id))
                    .cloned();
                CompactionCheckpoint {
                    first_kept_msg_id: first_real.id.clone(),
                    summary_message: existing_summary.map(|mut s| {
                        s.timestamp_epoch_ms = 0;
                        s.status_note = true;
                        s
                    }),
                    pruned_through_msg_id: pruned_through,
                    tool_max_chars,
                    strip_reasoning_through_msg_id: None,
                    ctx_window: context_window,
                    is_local,
                }
            })
        } else {
            None
        };
        let after_prune_total = overhead_tokens + Self::estimate_history_tokens(&pruned_msgs);
        if after_prune_total <= trigger_tokens {
            return CompactionResult {
                messages: pruned_msgs,
                system_prompt: effective_prompt,
                estimated_tokens_before: total_before,
                estimated_tokens_after: after_prune_total,
                pruned_tool_results: pruned_count,
                dropped_messages: 0,
                compacted: pruned_count > 0,
                checkpoint: stage1_checkpoint,
                llm_summary_input: None,
            };
        }

        // Stage 2: compact older exchanges into a concise summary (deterministic fallback, plus
        // optional structured 4-section LLM upgrade performed by `ChatTurnEngine`) while retaining
        // recent user exchanges intact (never splitting tool call/result pairs).
        let history_budget = retention_target.saturating_sub(overhead_tokens);
        let mut working = pruned_msgs;
        let mut dropped_messages = 0usize;
        let mut stage2_checkpoint: Option<CompactionCheckpoint> = None;
        let mut llm_summary_input: Option<CompactionSummaryInput> = None;

        let compacted_turns = {
            let segments = split_into_user_segments(&working);
            if segments.len() > 1 {
                // Keep as many trailing user exchanges verbatim as fit inside `verbatim_budget`
                // (always at least 1). Do NOT artificially truncate to 4 turns when a large window
                // (e.g. 200K–1M tokens) has plenty of room — throwing away dozens of turns on a
                // 1M model destroys context continuity and busts KV prefix caches unnecessarily.
                let mut kept_segments: VecDeque<&[ChatMessage]> = VecDeque::new();
                let mut kept_tokens = 0usize;
                let summary_reserve = (history_budget / 4).min(2_400);
                let verbatim_budget = history_budget.saturating_sub(summary_reserve);

                for seg in segments.iter().rev() {
                    let seg_tokens: usize = seg.iter().map(Self::estimate_message_tokens).sum();
                    let would_exceed = kept_tokens + seg_tokens > verbatim_budget;
                    if !kept_segments.is_empty() && would_exceed {
                        break;
                    }
                    kept_segments.push_front(seg);
                    kept_tokens += seg_tokens;
                }

                let dropped_segment_count = segments.len().saturating_sub(kept_segments.len());
                if dropped_segment_count > 0 {
                    let dropped_slice: Vec<&ChatMessage> = segments[..dropped_segment_count]
                        .iter()
                        .flat_map(|s| s.iter())
                        .collect();
                    dropped_messages = dropped_slice.len();

                    let summary_token_cap = if !is_local && context_window >= 64_000 {
                        2_600
                    } else {
                        1_000
                    };
                    let remaining_for_summary_chars = history_budget
                        .saturating_sub(kept_tokens)
                        .min(summary_token_cap)
                        .saturating_mul(3);
                    let mut final_messages = Vec::with_capacity(
                        1 + kept_segments.iter().map(|s| s.len()).sum::<usize>(),
                    );
                    let mut built_summary: Option<ChatMessage> = None;
                    if remaining_for_summary_chars >= 120 {
                        let summary_text = build_deterministic_compaction_summary(
                            &dropped_slice,
                            remaining_for_summary_chars,
                        );
                        llm_summary_input = build_compaction_summary_input(
                            &dropped_slice,
                            remaining_for_summary_chars,
                            context_window,
                        );
                        let summary_msg = ChatMessage {
                            id: format!("compaction-{}", Uuid::new_v4()),
                            role: ChatRole::User,
                            parts: vec![MessagePart::Text(summary_text)],
                            attachments: Vec::new(),
                            ui_submission: None,
                            pending: false,
                            fallback_service_name: None,
                            status_note: true,
                            responses_id: None,
                            // Keep timestamp 0 so `with_current_time` never stamps a fresh
                            // wall-clock string onto msg[0] and busts provider KV caches.
                            timestamp_epoch_ms: 0,
                            stat: None,
                            created_files: Vec::new(),
                        };
                        built_summary = Some(summary_msg.clone());
                        final_messages.push(summary_msg);
                    }
                    if let Some(first_kept) = kept_segments
                        .front()
                        .and_then(|seg| seg.first())
                        .filter(|m| !is_compaction_summary_message(m))
                    {
                        let pruned_through = stage1_pruned_through_id
                            .as_ref()
                            .filter(|id| {
                                kept_segments
                                    .iter()
                                    .flat_map(|s| s.iter())
                                    .any(|m| m.id == **id)
                            })
                            .cloned();
                        stage2_checkpoint = Some(CompactionCheckpoint {
                            first_kept_msg_id: first_kept.id.clone(),
                            summary_message: built_summary,
                            pruned_through_msg_id: pruned_through,
                            tool_max_chars,
                            strip_reasoning_through_msg_id: None,
                            ctx_window: context_window,
                            is_local,
                        });
                    }
                    for seg in kept_segments {
                        final_messages.extend(seg.iter().cloned());
                    }
                    Some(final_messages)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(rebuilt) = compacted_turns {
            working = rebuilt;
        }

        // Stage 3: if a single active multi-iteration tool loop still exceeds `trigger_tokens`,
        // compact older intra-turn tool iterations & verbose reasoning while keeping the user
        // prompt and latest tool batch intact.
        let mut after_total = overhead_tokens + Self::estimate_history_tokens(&working);
        if after_total > trigger_tokens {
            let (intra_msgs, extra_pruned, extra_dropped) = compact_single_turn_tool_iterations(
                &working,
                history_budget,
                tool_max_chars,
                false,
            );
            pruned_count += extra_pruned;
            dropped_messages += extra_dropped;
            working = intra_msgs;
            after_total = overhead_tokens
                + working
                    .iter()
                    .map(Self::estimate_message_tokens)
                    .sum::<usize>();
        }

        let compacted = dropped_messages > 0 || pruned_count > 0 || after_total < total_before;
        CompactionResult {
            messages: working,
            system_prompt: effective_prompt,
            estimated_tokens_before: total_before,
            estimated_tokens_after: after_total,
            pruned_tool_results: pruned_count,
            dropped_messages,
            compacted,
            checkpoint: stage2_checkpoint.or(stage1_checkpoint),
            llm_summary_input,
        }
    }

    /// Emergency aggressive compaction invoked after a provider rejects a request with a
    /// context-overflow error (e.g. `exceed_context_size_error`, `context_length_exceeded`).
    ///
    /// Trims/summarizes older tool outputs, reasoning traces, earlier user exchanges, and
    /// multi-iteration intra-turn tool rounds so the prompt fits `<= target_ratio` (default `0.50`)
    /// of `context_window`.
    pub fn compact_for_context_overflow(
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
        context_window: usize,
        target_ratio: f64,
    ) -> CompactionResult {
        let window = context_window.max(1_024);
        let target_tokens = ((window as f64) * target_ratio.clamp(0.20, 0.60)) as usize;
        let effective_prompt = system_prompt.map(ToString::to_string);
        let prompt_tokens = effective_prompt
            .as_deref()
            .map(|p| Self::estimate_tokens(p, false))
            .unwrap_or(0);
        let tool_tokens = Self::estimate_tool_schemas_tokens(tools);
        let overhead_tokens = prompt_tokens + tool_tokens;
        let history_budget = target_tokens.saturating_sub(overhead_tokens).max(512);

        let total_before = overhead_tokens
            + messages
                .iter()
                .map(Self::estimate_message_tokens)
                .sum::<usize>();

        // 1. Strip verbose reasoning traces from assistant messages (preserving text & tool calls).
        let (mut working, _) = strip_non_essential_reasoning(messages, true);

        // 2. Aggressively prune all historic and prior-iteration tool results.
        let step2_cutoff_idx = ToolResultPruner::prior_iteration_cutoff(&working, 1);
        let step2_pruned_through_id =
            (step2_cutoff_idx > 0).then(|| working[step2_cutoff_idx - 1].id.clone());
        let (pruned, mut pruned_count) = if step2_cutoff_idx == 0 {
            (working.clone(), 0)
        } else {
            ToolResultPruner::prune_tool_results_before(
                &working,
                step2_cutoff_idx,
                OVERFLOW_PRIOR_TOOL_MAX_CHARS,
            )
        };
        working = pruned;

        let mut dropped_messages = 0usize;
        let mut after_total = overhead_tokens + Self::estimate_history_tokens(&working);
        let mut overflow_checkpoint: Option<CompactionCheckpoint> = None;
        let mut llm_summary_input: Option<CompactionSummaryInput> = None;

        // 3. If still above target and multiple user turns exist, keep only the latest exchange
        //    plus a compact digest of earlier turns.
        if after_total > target_tokens {
            let segments = split_into_user_segments(&working);
            if segments.len() > 1 {
                let dropped_slice: Vec<&ChatMessage> = segments[..segments.len() - 1]
                    .iter()
                    .flat_map(|s| s.iter())
                    .collect();
                dropped_messages += dropped_slice.len();
                let summary_token_cap = if window >= 64_000 { 1_000 } else { 200 };
                let summary_chars = (history_budget / 4).min(summary_token_cap).saturating_mul(3);
                let mut rebuilt = Vec::new();
                let mut built_summary: Option<ChatMessage> = None;
                if summary_chars >= 120 {
                    let summary_text =
                        build_deterministic_compaction_summary(&dropped_slice, summary_chars);
                    llm_summary_input =
                        build_compaction_summary_input(&dropped_slice, summary_chars, window);
                    let summary_msg = ChatMessage {
                        id: format!("compaction-overflow-{}", Uuid::new_v4()),
                        role: ChatRole::User,
                        parts: vec![MessagePart::Text(summary_text)],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: 0,
                        stat: None,
                        created_files: Vec::new(),
                    };
                    built_summary = Some(summary_msg.clone());
                    rebuilt.push(summary_msg);
                }
                if let Some(last_seg) = segments.last() {
                    if let Some(first_kept) = last_seg
                        .first()
                        .filter(|m| !is_compaction_summary_message(m))
                    {
                        let pruned_through = step2_pruned_through_id
                            .as_ref()
                            .filter(|id| last_seg.iter().any(|m| m.id == **id))
                            .cloned();
                        overflow_checkpoint = Some(CompactionCheckpoint {
                            first_kept_msg_id: first_kept.id.clone(),
                            summary_message: built_summary,
                            pruned_through_msg_id: pruned_through,
                            tool_max_chars: OVERFLOW_PRIOR_TOOL_MAX_CHARS,
                            strip_reasoning_through_msg_id: last_seg.last().map(|m| m.id.clone()),
                            ctx_window: window,
                            is_local: false,
                        });
                    }
                    rebuilt.extend(last_seg.iter().cloned());
                }
                working = rebuilt;
                after_total = overhead_tokens
                    + working
                        .iter()
                        .map(Self::estimate_message_tokens)
                        .sum::<usize>();
            }
        }

        // 4. If still above target, collapse older intra-turn tool iterations and cap remaining
        //    tool outputs (including the latest batch if oversized).
        if after_total > target_tokens {
            let (intra_msgs, extra_pruned, extra_dropped) = compact_single_turn_tool_iterations(
                &working,
                history_budget,
                OVERFLOW_LATEST_TOOL_MAX_CHARS,
                true,
            );
            pruned_count += extra_pruned;
            dropped_messages += extra_dropped;
            working = intra_msgs;
            after_total = overhead_tokens
                + working
                    .iter()
                    .map(Self::estimate_message_tokens)
                    .sum::<usize>();
        }

        // 5. Final safety cap: if even the latest tool result(s) push us past `target_tokens`,
        //    scale down all remaining tool results to fit cleanly under budget.
        if after_total > target_tokens {
            let tool_msg_count = working
                .iter()
                .filter(|m| m.role == ChatRole::Tool)
                .count()
                .max(1);
            let per_tool_chars = ((history_budget / tool_msg_count) * 3 / 2)
                .clamp(OVERFLOW_MIN_TOOL_MAX_CHARS, OVERFLOW_LATEST_TOOL_MAX_CHARS);
            let (tight_msgs, extra_pruned) =
                ToolResultPruner::prune_prior_iteration_tool_results(&working, 0, per_tool_chars);
            pruned_count += extra_pruned;
            working = tight_msgs;
            after_total = overhead_tokens
                + working
                    .iter()
                    .map(Self::estimate_message_tokens)
                    .sum::<usize>();
        }

        let compacted = dropped_messages > 0 || pruned_count > 0 || after_total < total_before;
        CompactionResult {
            messages: working,
            system_prompt: effective_prompt,
            estimated_tokens_before: total_before,
            estimated_tokens_after: after_total,
            pruned_tool_results: pruned_count,
            dropped_messages,
            compacted,
            checkpoint: overflow_checkpoint,
            llm_summary_input,
        }
    }
}

/// Strips `MessagePart::Reasoning` from assistant messages whenever another part (`Text` or
/// `ToolCall`) is present. When `strip_all` is `false`, preserves reasoning on the very last
/// assistant message.
fn strip_non_essential_reasoning(
    messages: &[ChatMessage],
    strip_all: bool,
) -> (Vec<ChatMessage>, usize) {
    let last_assistant_idx = if strip_all {
        None
    } else {
        messages.iter().rposition(|m| m.role == ChatRole::Assistant)
    };
    let mut stripped = 0usize;
    let out = messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            if msg.role != ChatRole::Assistant || last_assistant_idx == Some(idx) {
                return msg.clone();
            }
            let has_non_reasoning = msg
                .parts
                .iter()
                .any(|p| !matches!(p, MessagePart::Reasoning(_)));
            if !has_non_reasoning {
                return msg.clone();
            }
            let had_reasoning = msg
                .parts
                .iter()
                .any(|p| matches!(p, MessagePart::Reasoning(_)));
            if !had_reasoning {
                return msg.clone();
            }
            stripped += 1;
            let mut cloned = msg.clone();
            cloned
                .parts
                .retain(|p| !matches!(p, MessagePart::Reasoning(_)));
            cloned
        })
        .collect();
    (out, stripped)
}

const INTRA_TURN_COMPACT_MARKER: &str = "\n\n[Earlier tool steps compacted]\n";

/// Compacts a multi-iteration tool loop inside the latest user turn while preserving valid
/// `User -> Assistant(ToolCall) -> Tool(ToolResult)` pairing.
fn compact_single_turn_tool_iterations(
    messages: &[ChatMessage],
    history_budget: usize,
    tool_cap_chars: usize,
    aggressive: bool,
) -> (Vec<ChatMessage>, usize, usize) {
    let (mut working, _) = strip_non_essential_reasoning(messages, aggressive);
    let mut pruned_count = 0usize;
    let mut dropped_count = 0usize;

    let current_tokens = |msgs: &[ChatMessage]| -> usize {
        msgs.iter()
            .map(PromptBudgetArbitrator::estimate_message_tokens)
            .sum()
    };

    if current_tokens(&working) <= history_budget {
        return (working, pruned_count, dropped_count);
    }

    // Locate the active user turn tail starting at the last non-status User message (or last User).
    let last_user_idx = working
        .iter()
        .rposition(|m| m.role == ChatRole::User && !m.status_note)
        .or_else(|| working.iter().rposition(|m| m.role == ChatRole::User))
        .unwrap_or(0);

    // Partition everything after `last_user_idx` into atomic groups so ToolCall + ToolResult pairs
    // are never split.
    if last_user_idx + 1 < working.len() {
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut i = last_user_idx + 1;
        while i < working.len() {
            let start = i;
            if working[i].role == ChatRole::Assistant
                && working[i]
                    .parts
                    .iter()
                    .any(|p| matches!(p, MessagePart::ToolCall { .. }))
            {
                i += 1;
                while i < working.len() && working[i].role == ChatRole::Tool {
                    i += 1;
                }
            } else {
                i += 1;
            }
            groups.push((start, i));
        }

        if groups.len() > 1 {
            let summary_max_chars = (history_budget / 4).clamp(160, 600);
            let summary_reserve = (summary_max_chars / 3).max(80);
            let prefix_tokens = current_tokens(&working[..=last_user_idx]);
            // Drop only as many oldest atomic tool groups as needed to fit back within
            // `history_budget`, always preserving at least the latest atomic group verbatim.
            let mut keep_group_idx = groups.len() - 1;
            let mut kept_tail_tokens = current_tokens(&working[groups[keep_group_idx].0..]);
            while keep_group_idx > 1 {
                let prev = groups[keep_group_idx - 1];
                let prev_tokens = current_tokens(&working[prev.0..prev.1]);
                if prefix_tokens + summary_reserve + kept_tail_tokens + prev_tokens
                    <= history_budget
                {
                    keep_group_idx -= 1;
                    kept_tail_tokens += prev_tokens;
                } else {
                    break;
                }
            }

            let keep_start = groups[keep_group_idx].0;
            let dropped_slice: Vec<&ChatMessage> =
                working[(last_user_idx + 1)..keep_start].iter().collect();
            dropped_count += dropped_slice.len();

            let summary_text =
                build_deterministic_compaction_summary(&dropped_slice, summary_max_chars);

            let mut rebuilt = Vec::with_capacity(working.len() - dropped_slice.len());
            rebuilt.extend(working[..last_user_idx].iter().cloned());

            let mut anchor_user = working[last_user_idx].clone();
            if anchor_user.role == ChatRole::User {
                if let Some(MessagePart::Text(existing)) = anchor_user
                    .parts
                    .iter_mut()
                    .find(|p| matches!(p, MessagePart::Text(_)))
                {
                    // Replace any prior intra-turn compaction suffix instead of stacking
                    // duplicate summaries across repeated tool iterations.
                    if let Some(pos) = existing.find(INTRA_TURN_COMPACT_MARKER) {
                        existing.truncate(pos);
                    }
                    existing.push_str(INTRA_TURN_COMPACT_MARKER);
                    existing.push_str(&summary_text);
                } else {
                    anchor_user.parts.push(MessagePart::Text(format!(
                        "{INTRA_TURN_COMPACT_MARKER}{summary_text}"
                    )));
                }
                rebuilt.push(anchor_user);
            } else {
                rebuilt.push(anchor_user);
                rebuilt.push(ChatMessage {
                    id: format!("compaction-iter-{}", Uuid::new_v4()),
                    role: ChatRole::User,
                    parts: vec![MessagePart::Text(summary_text)],
                    attachments: Vec::new(),
                    ui_submission: None,
                    pending: false,
                    fallback_service_name: None,
                    status_note: true,
                    responses_id: None,
                    timestamp_epoch_ms: 0,
                    stat: None,
                    created_files: Vec::new(),
                });
            }

            rebuilt.extend(working[keep_start..].iter().cloned());
            working = rebuilt;
        }
    }

    if current_tokens(&working) > history_budget {
        let (capped, extra_pruned) =
            ToolResultPruner::prune_prior_iteration_tool_results(&working, 0, tool_cap_chars);
        pruned_count += extra_pruned;
        working = capped;
    }

    (working, pruned_count, dropped_count)
}

/// Finds the start index of the last `keep_recent_user_turns` user messages.
fn find_recent_user_cutoff(messages: &[ChatMessage], keep_recent_user_turns: usize) -> usize {
    if keep_recent_user_turns == 0 {
        return messages.len();
    }
    let mut seen_users = 0usize;
    for (idx, msg) in messages.iter().enumerate().rev() {
        if msg.role == ChatRole::User {
            seen_users += 1;
            if seen_users == keep_recent_user_turns {
                return idx;
            }
        }
    }
    0
}

/// Splits a flat message list into user-anchored exchange segments so assistant tool calls and
/// their subsequent `ChatRole::Tool` replies always move or stay together.
fn split_into_user_segments(messages: &[ChatMessage]) -> Vec<&[ChatMessage]> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut starts = vec![0usize];
    for (idx, msg) in messages.iter().enumerate().skip(1) {
        if msg.role == ChatRole::User {
            starts.push(idx);
        }
    }
    let mut segments = Vec::with_capacity(starts.len());
    for i in 0..starts.len() {
        let start = starts[i];
        let end = starts.get(i + 1).copied().unwrap_or(messages.len());
        segments.push(&messages[start..end]);
    }
    segments
}

fn build_deterministic_compaction_summary(dropped: &[&ChatMessage], max_chars: usize) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "[Earlier conversation compacted ({} messages summarized to stay within context window)]",
        dropped.len()
    ));
    for msg in dropped {
        match msg.role {
            ChatRole::User => {
                let text = msg.text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    lines.push(format!(
                        "- User: {}",
                        ToolResultPruner::prune_str(trimmed, 240)
                    ));
                }
            }
            ChatRole::Assistant => {
                let text = msg.text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    lines.push(format!(
                        "- Assistant: {}",
                        ToolResultPruner::prune_str(trimmed, 240)
                    ));
                }
                for part in &msg.parts {
                    if let MessagePart::ToolCall { name, .. } = part {
                        lines.push(format!("- Called tool: {name}"));
                    }
                }
            }
            ChatRole::Tool => {
                if let Some((_, tool_name, content, _)) = msg.tool_result() {
                    let label = tool_name.as_deref().unwrap_or("tool");
                    lines.push(format!(
                        "- Tool {label}: {}",
                        ToolResultPruner::prune_str(
                            content.trim(),
                            COMPACTION_TRANSCRIPT_TOOL_MAX_CHARS.min(200),
                        )
                    ));
                }
            }
        }
    }
    let joined = lines.join("\n");
    ToolResultPruner::prune_str(&joined, max_chars)
}

fn build_compaction_summary_input(
    dropped: &[&ChatMessage],
    max_summary_chars: usize,
    context_window: usize,
) -> Option<CompactionSummaryInput> {
    if dropped.is_empty() || max_summary_chars < 240 {
        return None;
    }
    let transcript_cap = (context_window / 2).saturating_mul(3).min(48_000).max(2_000);
    let mut prior_summary: Option<String> = None;
    let mut lines = Vec::with_capacity(dropped.len());
    for msg in dropped {
        if is_compaction_summary_message(msg) {
            let t = msg.text();
            if !t.trim().is_empty() {
                prior_summary = Some(ToolResultPruner::prune_str(t.trim(), 8_000));
            }
            continue;
        }
        match msg.role {
            ChatRole::User => {
                let text = msg.text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    lines.push(format!(
                        "USER: {}",
                        ToolResultPruner::prune_str(trimmed, 2_400)
                    ));
                }
            }
            ChatRole::Assistant => {
                let text = msg.text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    lines.push(format!(
                        "ASSISTANT: {}",
                        ToolResultPruner::prune_str(trimmed, 2_400)
                    ));
                }
                for part in &msg.parts {
                    if let MessagePart::ToolCall {
                        name, arguments, ..
                    } = part
                    {
                        lines.push(format!(
                            "TOOL_CALL {name}({})",
                            ToolResultPruner::prune_str(arguments.trim(), 320)
                        ));
                    }
                }
            }
            ChatRole::Tool => {
                if let Some((_, tool_name, content, _)) = msg.tool_result() {
                    let label = tool_name.as_deref().unwrap_or("tool");
                    lines.push(format!(
                        "TOOL_RESULT {label}: {}",
                        ToolResultPruner::prune_str(
                            content.trim(),
                            COMPACTION_TRANSCRIPT_TOOL_MAX_CHARS,
                        )
                    ));
                }
            }
        }
    }
    if lines.is_empty() && prior_summary.is_none() {
        return None;
    }
    let joined = lines.join("\n");
    let dropped_transcript = ToolResultPruner::prune_str(&joined, transcript_cap);
    Some(CompactionSummaryInput {
        dropped_transcript,
        prior_summary,
        max_summary_chars,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::service_by_id;

    fn make_msg(id: &str, role: ChatRole, parts: Vec<MessagePart>) -> ChatMessage {
        ChatMessage {
            id: id.into(),
            role,
            parts,
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1_700_000_000_000,
            stat: None,
            created_files: Vec::new(),
        }
    }

    #[test]
    fn tool_result_pruner_is_unicode_safe() {
        // Mix CJK, 4-byte emoji, and accented characters to ensure no UTF-8 boundary panic.
        let payload = "🎉🚀日本語テスト_éàü_".repeat(80);
        let pruned = ToolResultPruner::prune_str(&payload, 100);
        assert!(pruned.contains("…[pruned "));
        assert!(pruned.starts_with("🎉🚀日本語"));
        assert!(pruned.ends_with("éàü_"));
        assert!(std::str::from_utf8(pruned.as_bytes()).is_ok());

        // Short strings are returned verbatim.
        assert_eq!(ToolResultPruner::prune_str("héllo 🌍", 50), "héllo 🌍");
    }

    #[test]
    fn local_compaction_preserves_system_prompt_verbatim() {
        let prompt = "## Identity\nYou are Gestu.\n\n## Interactive UI & Widgets\nUse ```gestu-ui``` blocks.\n\n## Pinned Notes\nBuy milk.";
        let res = PromptBudgetArbitrator::compact_history_if_needed(
            &[],
            Some(prompt),
            &[],
            8_192,
            LOCAL_COMPACTION_THRESHOLD,
            true,
        );
        assert_eq!(res.system_prompt.as_deref(), Some(prompt));
    }

    #[test]
    fn thresholds_match_80_85_87_rules() {
        let litert = service_by_id("litert");
        let meta = service_by_id("meta");
        let openai = service_by_id("openai");

        let plain = ServiceCredentials::default();
        let managed = ServiceCredentials {
            is_managed_route: true,
            ..Default::default()
        };
        let free_managed = ServiceCredentials {
            is_free_managed_route: true,
            ..Default::default()
        };

        assert!(
            (PromptBudgetArbitrator::compaction_threshold_for(&meta, &plain) - 0.87).abs() < 1e-6
        );
        assert!(
            (PromptBudgetArbitrator::compaction_threshold_for(&openai, &managed) - 0.80).abs()
                < 1e-6
        );
        assert!(
            (PromptBudgetArbitrator::compaction_threshold_for(&openai, &free_managed) - 0.80).abs()
                < 1e-6
        );
        assert!(
            (PromptBudgetArbitrator::compaction_threshold_for(&litert, &plain) - 0.85).abs() < 1e-6
        );
        assert!(
            (PromptBudgetArbitrator::compaction_threshold_for(&openai, &plain) - 0.87).abs() < 1e-6
        );
    }

    #[test]
    fn compaction_soft_prunes_old_tool_results_first_then_compacts_old_turns() {
        // Build 6 exchanges where exchange 1 has a giant tool output.
        let mut history = Vec::new();
        for i in 0..6 {
            history.push(make_msg(
                &format!("u{i}"),
                ChatRole::User,
                vec![MessagePart::Text(format!(
                    "Question {i}: {}",
                    "hello world ".repeat(40)
                ))],
            ));
            if i == 0 {
                history.push(make_msg(
                    "a0-call",
                    ChatRole::Assistant,
                    vec![MessagePart::ToolCall {
                        id: "c0".into(),
                        name: "fs_read".into(),
                        arguments: "{}".into(),
                        thought_signature: None,
                        responses_reasoning_items: None,
                    }],
                ));
                history.push(make_msg(
                    "t0",
                    ChatRole::Tool,
                    vec![MessagePart::ToolResult {
                        tool_call_id: Some("c0".into()),
                        tool_name: Some("fs_read".into()),
                        content: "🦀".repeat(5_000),
                        duration_ms: Some(5),
                    }],
                ));
            }
            history.push(make_msg(
                &format!("a{i}"),
                ChatRole::Assistant,
                vec![MessagePart::Text(format!(
                    "Answer {i}: {}",
                    "details here ".repeat(40)
                ))],
            ));
        }

        // Case 1: Window sized so total (~4200 tok) exceeds 85% of (4800 - 512) = 3644 tok,
        // and pruning the 5k-char tool result brings it cleanly below 3644 without dropping turns.
        let soft = PromptBudgetArbitrator::compact_history_if_needed(
            &history,
            Some("System prompt"),
            &[],
            4_800,
            LOCAL_COMPACTION_THRESHOLD,
            true,
        );
        assert!(soft.compacted);
        assert_eq!(soft.pruned_tool_results, 1);
        assert_eq!(soft.dropped_messages, 0);
        assert_eq!(soft.messages.len(), history.len());

        // Case 2: Tight window forces full compaction of older exchanges while keeping newest turns.
        let hard = PromptBudgetArbitrator::compact_history_if_needed(
            &history,
            Some("System prompt"),
            &[],
            2_048,
            LOCAL_COMPACTION_THRESHOLD,
            true,
        );
        assert!(hard.compacted);
        assert!(hard.dropped_messages > 0);
        assert!(hard.estimated_tokens_after < hard.estimated_tokens_before);
        // Latest user question and answer are always preserved verbatim.
        assert!(
            hard.messages
                .iter()
                .any(|m| m.text().contains("Question 5:"))
        );
        assert!(hard.messages.iter().any(|m| m.text().contains("Answer 5:")));
        // Summary note carries compacted earlier turns.
        assert!(
            hard.messages[0]
                .text()
                .contains("Earlier conversation compacted")
        );
    }

    #[test]
    fn local_budget_reserves_thinking_headroom_and_prunes_prior_iterations_at_65_percent() {
        // Default 32K local n_ctx reserves >= 6,000 tokens headroom (~24K effective prompt budget).
        let budget = PromptBudgetArbitrator::effective_input_budget(32_768, true);
        assert!(
            32_768 - budget >= 6_000,
            "expected >= 6000 tokens headroom, got {}",
            32_768 - budget
        );
        assert!(
            (20_000..=26_768).contains(&budget),
            "unexpected local budget: {budget}"
        );

        // Single user turn with 4 consecutive web_fetch/read_result iterations (~17.5k tokens,
        // between 65% = 15,974 and 85% = 20,889 of 24,576 local budget).
        let mut history = vec![make_msg(
            "u0",
            ChatRole::User,
            vec![MessagePart::Text(
                "Help me pick a weekend hike near Toronto.".into(),
            )],
        )];
        let tool_names = ["web_search", "web_fetch", "read_result", "web_fetch"];
        for (i, name) in tool_names.iter().enumerate() {
            history.push(make_msg(
                &format!("a{i}"),
                ChatRole::Assistant,
                vec![MessagePart::ToolCall {
                    id: format!("c{i}"),
                    name: (*name).into(),
                    arguments: r#"{"query":"toronto hikes"}"#.into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                }],
            ));
            history.push(make_msg(
                &format!("t{i}"),
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some(format!("c{i}")),
                    tool_name: Some((*name).into()),
                    content: format!("RESULT_{i}_START ").repeat(850),
                    duration_ms: Some(12),
                }],
            ));
        }

        let res = PromptBudgetArbitrator::compact_history_if_needed(
            &history,
            Some("System prompt"),
            &[],
            32_768,
            LOCAL_COMPACTION_THRESHOLD,
            true,
        );
        assert!(res.compacted, "expected 65% local tool-pruning to trigger");
        assert_eq!(
            res.pruned_tool_results, 3,
            "older 3 iterations should be pruned"
        );
        assert_eq!(res.dropped_messages, 0);
        assert!(res.estimated_tokens_after < res.estimated_tokens_before);

        // Older 3 tool results are pruned down to ~400 chars (+ ellipsis marker),
        // while the latest iteration's tool output (t3) stays untouched.
        for i in 0..3 {
            let tool_msg = res
                .messages
                .iter()
                .find(|m| m.id == format!("t{i}"))
                .expect("prior tool message kept");
            let (_, _, content, _) = tool_msg.tool_result().expect("tool result");
            assert!(
                content.chars().count() <= LOCAL_PRIOR_TOOL_RESULT_MAX_CHARS + 40,
                "expected t{i} pruned to ~400 chars, got {}",
                content.chars().count()
            );
            assert!(content.contains("…[pruned "));
        }
        let latest_tool = res
            .messages
            .iter()
            .find(|m| m.id == "t3")
            .expect("latest tool message kept");
        let (_, _, latest_content, _) = latest_tool.tool_result().expect("latest tool result");
        assert!(
            !latest_content.contains("…[pruned "),
            "latest iteration tool result must stay verbatim"
        );
    }

    #[test]
    fn cap_local_tool_result_tightens_verbose_web_tools_on_multi_iteration_turns() {
        let huge = "Trail guide details and reviews. ".repeat(400); // > 13,000 chars
        let first = ToolResultPruner::cap_local_tool_result("web_fetch", &huge, 0);
        let second = ToolResultPruner::cap_local_tool_result("web_fetch", &huge, 1);
        let read_res = ToolResultPruner::cap_local_tool_result("read_result", &huge, 2);
        let other = ToolResultPruner::cap_local_tool_result("calendar_list", &huge, 0);

        assert!(first.chars().count() <= LOCAL_VERBOSE_TOOL_RESULT_MAX_CHARS + 40);
        assert!(second.chars().count() <= LOCAL_VERBOSE_TOOL_RESULT_MULTI_ITER_MAX_CHARS + 40);
        assert!(read_res.chars().count() <= LOCAL_VERBOSE_TOOL_RESULT_MULTI_ITER_MAX_CHARS + 40);
        assert!(other.chars().count() <= LOCAL_TOOL_RESULT_MAX_CHARS + 40);
        assert!(second.chars().count() < first.chars().count());

        // Native compact browser_* snapshots (~3.5-4.5K chars) must NOT be slashed down to
        // LOCAL_VERBOSE_TOOL_RESULT_MULTI_ITER_MAX_CHARS (2000) on multi-iteration turns.
        let compact_browser = "x".repeat(4_200);
        let nav_iter3 =
            ToolResultPruner::cap_local_tool_result("browser_click", &compact_browser, 3);
        assert_eq!(nav_iter3.chars().count(), 4_200);
        assert!(!nav_iter3.contains("…[pruned "));
        let huge_browser = "y".repeat(9_000);
        let capped_browser =
            ToolResultPruner::cap_local_tool_result("browser_snapshot", &huge_browser, 2);
        assert!(
            capped_browser.chars().count() <= LOCAL_BROWSER_TOOL_RESULT_MULTI_ITER_MAX_CHARS + 40
        );
    }

    #[test]
    fn context_overflow_compaction_shrinks_tool_heavy_history_under_half_n_ctx() {
        // Reproduce the exact 7-iteration single-turn tool loop that exceeded 32,768 tokens.
        let mut history = vec![make_msg(
            "u0",
            ChatRole::User,
            vec![MessagePart::Text(
                "Help me pick a weekend hike near Toronto — give me 3 options to choose from."
                    .into(),
            )],
        )];
        let sequence = [
            "web_search",
            "web_fetch",
            "read_result",
            "read_result",
            "web_fetch",
            "web_fetch",
            "web_fetch",
        ];
        for (i, tool) in sequence.iter().enumerate() {
            history.push(make_msg(
                &format!("a{i}"),
                ChatRole::Assistant,
                vec![
                    MessagePart::Reasoning(format!(
                        "Thinking step {i}: {}",
                        "pondering ".repeat(120)
                    )),
                    MessagePart::ToolCall {
                        id: format!("call_{i}"),
                        name: (*tool).into(),
                        arguments: format!(r#"{{"url":"https://example.com/hike-{i}"}}"#),
                        thought_signature: None,
                        responses_reasoning_items: None,
                    },
                ],
            ));
            history.push(make_msg(
                &format!("t{i}"),
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some(format!("call_{i}")),
                    tool_name: Some((*tool).into()),
                    content: format!("PAGE_{i}: {}", "trail data & html content ".repeat(500)),
                    duration_ms: Some(45),
                }],
            ));
        }

        let res = PromptBudgetArbitrator::compact_for_context_overflow(
            &history,
            Some("You are Gestu."),
            &[],
            32_768,
            0.50,
        );
        assert!(res.compacted);
        assert!(
            res.estimated_tokens_before > 32_768,
            "fixture must exceed 32K before compaction, got {}",
            res.estimated_tokens_before
        );
        assert!(
            res.estimated_tokens_after <= 16_384,
            "overflow compaction must fit <= 50% of 32,768 (16,384), got {}",
            res.estimated_tokens_after
        );
        // Original user prompt is preserved.
        assert!(
            res.messages
                .iter()
                .any(|m| m.role == ChatRole::User && m.text().contains("weekend hike near Toronto"))
        );
        // Every remaining Tool message has a matching preceding Assistant ToolCall.
        let mut seen_call_ids = std::collections::HashSet::new();
        for msg in &res.messages {
            for part in &msg.parts {
                if let MessagePart::ToolCall { id, .. } = part {
                    seen_call_ids.insert(id.clone());
                }
                if let MessagePart::ToolResult {
                    tool_call_id: Some(id),
                    ..
                } = part
                {
                    assert!(
                        seen_call_ids.contains(id),
                        "orphaned tool result for call id {id}"
                    );
                }
            }
        }
    }

    #[test]
    fn repeated_intra_turn_compaction_replaces_digest_instead_of_stacking() {
        let mut history = vec![make_msg(
            "u0",
            ChatRole::User,
            vec![MessagePart::Text("Check AI news for today.".into())],
        )];
        for i in 0..8 {
            history.push(make_msg(
                &format!("a{i}"),
                ChatRole::Assistant,
                vec![MessagePart::ToolCall {
                    id: format!("call_{i}"),
                    name: "web_search".into(),
                    arguments: format!(r#"{{"query":"AI news batch {i}"}}"#),
                    thought_signature: None,
                    responses_reasoning_items: None,
                }],
            ));
            history.push(make_msg(
                &format!("t{i}"),
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some(format!("call_{i}")),
                    tool_name: Some("web_search".into()),
                    content: format!("Headline {i}: {}", "AI news summary item ".repeat(220)),
                    duration_ms: Some(120),
                }],
            ));
            let res = PromptBudgetArbitrator::compact_history_if_needed(
                &history,
                Some("You are Gestu."),
                &[],
                8_192,
                0.85,
                true,
            );
            if res.compacted {
                history = res.messages;
            }
        }
        let user_text = history[0].text();
        assert!(user_text.contains("Check AI news for today."));
        let marker_count = user_text.matches("[Earlier tool steps compacted]").count();
        assert!(
            marker_count <= 1,
            "expected at most 1 intra-turn compaction digest, found {marker_count}: {user_text}"
        );
    }

    #[test]
    fn one_million_context_models_do_not_compact_prematurely_and_retain_full_budget() {
        let deepseek = service_by_id("deepseek");
        let fireworks = service_by_id("fireworksai");
        let openai = service_by_id("openai");
        let xai = service_by_id("xai");

        let creds = |model: &str| ServiceCredentials {
            model_id: model.to_string(),
            ..Default::default()
        };

        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(
                &deepseek,
                &creds("deepseek-flash"),
                None
            ),
            1_000_000
        );
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(
                &fireworks,
                &creds("accounts/fireworks/models/deepseek-v4p1-flash-1017"),
                None
            ),
            1_000_000
        );
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&openai, &creds("gpt-4.1"), None),
            1_000_000
        );
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&openai, &creds("gpt-5"), None),
            400_000
        );
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&xai, &creds("grok-4.6"), None),
            500_000
        );
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&xai, &creds("grok-4-fast"), None),
            2_000_000
        );

        // A ~150K-token conversation on a 1M DeepSeek model MUST NOT compact (previously triggered at 110.5K!).
        let mut big_history = Vec::new();
        for i in 0..15 {
            big_history.push(make_msg(
                &format!("u{i}"),
                ChatRole::User,
                vec![MessagePart::Text(format!(
                    "Turn {i}: {}",
                    "word ".repeat(3_500)
                ))],
            ));
            big_history.push(make_msg(
                &format!("a{i}"),
                ChatRole::Assistant,
                vec![MessagePart::Text(format!(
                    "Reply {i}: {}",
                    "answer ".repeat(3_500)
                ))],
            ));
        }
        let res = PromptBudgetArbitrator::compact_history_if_needed(
            &big_history,
            Some("System prompt"),
            &[],
            1_000_000,
            REMOTE_COMPACTION_THRESHOLD,
            false,
        );
        assert!(
            !res.compacted,
            "150K history must NOT compact on a 1M window"
        );
        assert_eq!(res.dropped_messages, 0);

        // When Stage 2 DOES trigger on a 24-turn conversation that overflows, it must
        // keep as many recent turns as fit the 40% retention budget (more than the old cap of 4!).
        let mut medium_history = Vec::new();
        for i in 0..24 {
            medium_history.push(make_msg(
                &format!("mu{i}"),
                ChatRole::User,
                vec![MessagePart::Text(format!(
                    "Question {i}: {}",
                    "hello ".repeat(140)
                ))],
            ));
            medium_history.push(make_msg(
                &format!("ma{i}"),
                ChatRole::Assistant,
                vec![MessagePart::Text(format!(
                    "Answer {i}: {}",
                    "reply ".repeat(140)
                ))],
            ));
        }
        let stage2 = PromptBudgetArbitrator::compact_history_if_needed(
            &medium_history,
            Some("System prompt"),
            &[],
            12_000,
            REMOTE_COMPACTION_THRESHOLD,
            false,
        );
        assert!(stage2.compacted);
        let kept_user_turns = stage2
            .messages
            .iter()
            .filter(|m| m.role == ChatRole::User && !m.status_note)
            .count();
        assert!(
            kept_user_turns > COMPACTION_KEEP_RECENT,
            "expected Stage 2 to keep > {COMPACTION_KEEP_RECENT} turns within retention budget, kept {kept_user_turns}"
        );
    }

    #[test]
    fn compaction_checkpoint_prevents_per_turn_recompaction_and_keeps_kv_prefix_identical() {
        let mut full_history = Vec::new();
        for i in 0..14 {
            full_history.push(make_msg(
                &format!("u{i}"),
                ChatRole::User,
                vec![MessagePart::Text(format!(
                    "Question {i}: {}",
                    "hello ".repeat(320)
                ))],
            ));
            full_history.push(make_msg(
                &format!("ac{i}"),
                ChatRole::Assistant,
                vec![MessagePart::ToolCall {
                    id: format!("tc{i}"),
                    name: "fs_read".into(),
                    arguments: "{}".into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                }],
            ));
            full_history.push(make_msg(
                &format!("tr{i}"),
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some(format!("tc{i}")),
                    tool_name: Some("fs_read".into()),
                    content: format!("TOOL_{i}_DATA ").repeat(160),
                    duration_ms: Some(8),
                }],
            ));
            full_history.push(make_msg(
                &format!("a{i}"),
                ChatRole::Assistant,
                vec![MessagePart::Text(format!(
                    "Answer {i}: {}",
                    "reply ".repeat(260)
                ))],
            ));
        }

        // Turn 1: exceeds a 20K window -> compacts via Stage 1 + Stage 2 and emits checkpoint.
        let turn1 = PromptBudgetArbitrator::compact_history_if_needed(
            &full_history,
            Some("System prompt"),
            &[],
            20_000,
            REMOTE_COMPACTION_THRESHOLD,
            false,
        );
        assert!(turn1.compacted);
        assert!(turn1.dropped_messages > 0);
        // Synthetic summary at msg[0] must carry timestamp_epoch_ms == 0 & status_note == true.
        assert!(turn1.messages[0].status_note);
        assert_eq!(turn1.messages[0].timestamp_epoch_ms, 0);

        let cp = turn1
            .checkpoint
            .clone()
            .expect("Stage 2 compaction must emit a reusable checkpoint");
        // Verify JSON persistence round-trip.
        let json = serde_json::to_string(&cp).expect("serialize checkpoint");
        let cp_loaded: CompactionCheckpoint =
            serde_json::from_str(&json).expect("deserialize checkpoint");
        assert_eq!(cp_loaded, cp);

        // Append Turn 1's reply and Turn 2's new user message to the FULL uncompacted history.
        full_history.push(make_msg(
            "a14_new",
            ChatRole::Assistant,
            vec![MessagePart::Text("Short follow-up answer.".into())],
        ));
        full_history.push(make_msg(
            "u15_new",
            ChatRole::User,
            vec![MessagePart::Text("Quick follow-up question?".into())],
        ));

        // Turn 2: apply persisted checkpoint to full history.
        let turn2_seed = cp_loaded
            .apply(&full_history)
            .expect("checkpoint must apply cleanly to appended history");
        // Entire compacted prefix from Turn 1 is 100% byte-identical!
        assert_eq!(
            &turn2_seed[..turn1.messages.len()],
            turn1.messages.as_slice()
        );
        assert_eq!(turn2_seed.len(), turn1.messages.len() + 2);

        // Running `with_current_time` at two different wall-clock times leaves the prefix identical.
        let wire_t1 = crate::messages::with_current_time(&turn1.messages, Some(1_800_000_000_000));
        let wire_t2 = crate::messages::with_current_time(&turn2_seed, Some(1_900_000_000_000));
        assert_eq!(&wire_t2[..wire_t1.len()], wire_t1.as_slice());

        // Turn 2 MUST NOT re-compact!
        let turn2 = PromptBudgetArbitrator::compact_history_if_needed(
            &turn2_seed,
            Some("System prompt"),
            &[],
            20_000,
            REMOTE_COMPACTION_THRESHOLD,
            false,
        );
        assert!(
            !turn2.compacted,
            "Turn 2 must NOT re-compact when checkpoint is applied (before={}, after={})",
            turn2.estimated_tokens_before, turn2.estimated_tokens_after
        );
        assert_eq!(turn2.dropped_messages, 0);
        assert_eq!(turn2.pruned_tool_results, 0);

        // Second-generation compaction (growing Turn 2's already-compacted history past threshold)
        // must produce a new valid checkpoint anchored on a real message from full_history.
        for i in 16..28 {
            full_history.push(make_msg(
                &format!("u{i}"),
                ChatRole::User,
                vec![MessagePart::Text(format!(
                    "Round2 Q{i}: {}",
                    "more ".repeat(320)
                ))],
            ));
            full_history.push(make_msg(
                &format!("a{i}"),
                ChatRole::Assistant,
                vec![MessagePart::Text(format!(
                    "Round2 A{i}: {}",
                    "data ".repeat(320)
                ))],
            ));
        }
        let gen2_seed = cp_loaded
            .apply(&full_history)
            .expect("apply gen1 checkpoint");
        let gen2 = PromptBudgetArbitrator::compact_history_if_needed(
            &gen2_seed,
            Some("System prompt"),
            &[],
            20_000,
            REMOTE_COMPACTION_THRESHOLD,
            false,
        );
        assert!(gen2.compacted);
        let cp2 = gen2.checkpoint.expect("gen2 must emit updated checkpoint");
        assert!(
            !cp2.first_kept_msg_id.starts_with("compaction-"),
            "checkpoint anchor must be a real message id, got {}",
            cp2.first_kept_msg_id
        );
        let gen2_reapplied = cp2
            .apply(&full_history)
            .expect("gen2 checkpoint must apply cleanly to full_history");
        assert_eq!(gen2_reapplied, gen2.messages);

        // If full history is truncated before the anchor (e.g. edit-and-resend), apply returns None.
        assert!(cp2.apply(&full_history[..2]).is_none());
    }

    #[test]
    fn mixed_text_estimation_and_managed_context_windows() {
        let prose_with_fence = format!("{}```rs\nlet x = 1;\n```", "hello world ".repeat(100));
        let mixed = PromptBudgetArbitrator::estimate_mixed_text_tokens(&prose_with_fence);
        let all_structured = PromptBudgetArbitrator::estimate_tokens(&prose_with_fence, true);
        let all_prose = PromptBudgetArbitrator::estimate_tokens(&prose_with_fence, false);
        assert!(mixed >= all_prose && mixed < all_structured);

        let json_obj = r#"{"ok":true,"items":[1,2,3]}"#;
        assert_eq!(
            PromptBudgetArbitrator::estimate_mixed_text_tokens(json_obj),
            PromptBudgetArbitrator::estimate_tokens(json_obj, true),
        );

        let meta = service_by_id("meta");
        let pro_managed = ServiceCredentials {
            model_id: "gestu-pro-flash".into(),
            is_managed_route: true,
            ..Default::default()
        };
        let ultra_managed = ServiceCredentials {
            model_id: crate::pro::ULTRA_MANAGED_MODEL_ALIAS.into(),
            is_managed_route: true,
            ..Default::default()
        };
        let free_managed = ServiceCredentials {
            model_id: "gestu-free-flash".into(),
            is_managed_route: true,
            is_free_managed_route: true,
            ..Default::default()
        };
        let byok_meta = ServiceCredentials {
            model_id: "muse-ember-1.1".into(),
            ..Default::default()
        };
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&meta, &pro_managed, None),
            1_000_000
        );
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&meta, &ultra_managed, None),
            1_000_000
        );
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&meta, &free_managed, None),
            596_000
        );
        // All BYOK Meta Muse & DeepSeek-V4 models unlock full 1M context without artificial caps.
        assert_eq!(
            PromptBudgetArbitrator::resolve_context_window(&meta, &byok_meta, None),
            1_000_000
        );
        let openrouter = service_by_id("openrouter");
        let fireworks = service_by_id("fireworksai");
        let deepseek = service_by_id("deepseek");
        for (svc, model) in [
            (&meta, "muse-ember-1.0"),
            (&meta, "muse-spark-1.3"),
            (&meta, "muse-spark-1.1"),
            (&meta, "muse-wonder-1.0"),
            (&openrouter, "meta/muse-ember-1.1"),
            (&openrouter, "meta/muse-spark-open"),
            (&openrouter, "meta/muse-glimmer-1.5"),
            (&fireworks, "accounts/fireworks/models/muse-spark-open"),
            (&deepseek, "deepseek-v4"),
            (&deepseek, "deepseek-flash"),
            (&fireworks, "accounts/fireworks/models/deepseek-v4p1-flash-1017"),
        ] {
            let c = ServiceCredentials {
                model_id: model.into(),
                ..Default::default()
            };
            assert_eq!(
                PromptBudgetArbitrator::resolve_context_window(svc, &c, None),
                1_000_000,
                "expected 1M context window for {}/{model}",
                svc.id
            );
        }
    }

    #[test]
    fn prune_stale_desktop_history_strips_old_tool_images_and_compacts_old_desktop_json_safely() {
        use gestu_storage::models::Attachment;

        let mk_img = |name: &str, payload_len: usize| Attachment {
            data: "A".repeat(payload_len),
            mime_type: "image/jpeg".into(),
            file_name: Some(name.into()),
            uri: None,
            size_bytes: payload_len as i64,
        };

        let mk_big_ui_tree = |idx: usize| {
            let controls: Vec<Value> = (0..25)
                .map(|c| {
                    json!({
                        "type": "Button",
                        "name": format!("Control Item {idx}-{c}"),
                        "runtime_id": format!("42.{idx}.{c}"),
                        "rect": [10, c * 30, 140, 26],
                        "click_x": 80,
                        "click_y": c * 30 + 13,
                        "patterns": ["Invoke"]
                    })
                })
                .collect();
            json!({
                "success": true,
                "window_id": format!("win_{idx}"),
                "window_title": format!("App Window {idx}"),
                "frame_id": format!("frame_{idx}"),
                "screen_width": 1920,
                "screen_height": 1080,
                "control_count": controls.len(),
                "controls": controls,
            })
            .to_string()
        };

        let mk_big_observe = |idx: usize| {
            let legend = (1..=35)
                .map(|m| format!("[{m}] Button \"Action Button {idx}-{m}\""))
                .collect::<Vec<_>>()
                .join("\n");
            json!({
                "success": true,
                "window_id": format!("obs_win_{idx}"),
                "active_window": {"title": format!("Observed App {idx}")},
                "frame_id": format!("obs_frame_{idx}"),
                "mark_count": 35,
                "marks_legend": legend,
            })
            .to_string()
        };

        let big_email_body = json!({
            "success": true,
            "message": {
                "subject": "Your Twitch 2FA verification code",
                "from": "no-reply@twitch.tv",
                "body": format!("Your code is 849201. {}", "Email content mentioning \"controls\":[1,2] ".repeat(40))
            }
        })
        .to_string();

        let big_file_read = json!({
            "success": true,
            "path": "crates/gestu-tools/src/native_action.rs",
            "content": format!("fn inspect() {{ /* \"controls\":[], \"windows\":[] */ {} }}", "rust_code(); ".repeat(100))
        })
        .to_string();

        // Build multi-turn history ending with a new User message (Turn 2 boundary):
        // - Real user upload on u0 (even named desktop_screenshot.jpg!) must NEVER be touched.
        // - fs_read inline image (status_note=true, non-screenshot filename) must NEVER be touched.
        // - 4 tool screenshots (2 direct on ChatRole::Tool + 2 synthetic inline screenshots).
        // - 4 large desktop JSON blobs (2 desktop_ui_tree + 1 desktop_observe + 1 desktop_list_windows).
        // - 2 large non-desktop tool results (read_email + fs_read) must NEVER be touched.
        let mut u0 = make_msg(
            "u0",
            ChatRole::User,
            vec![MessagePart::Text("Help me configure this app".into())],
        );
        u0.attachments.push(mk_img("desktop_screenshot.jpg", 2048));

        let mut t0 = make_msg(
            "t0",
            ChatRole::Tool,
            vec![MessagePart::ToolResult {
                tool_call_id: Some("c0".into()),
                tool_name: Some("desktop_ui_tree".into()),
                content: mk_big_ui_tree(0),
                duration_ms: Some(15),
            }],
        );
        t0.attachments.push(mk_img("shot0.jpg", 4096));
        t0.responses_id = Some("resp_old".into());

        let t_email = make_msg(
            "t_email",
            ChatRole::Tool,
            vec![MessagePart::ToolResult {
                tool_call_id: Some("ce".into()),
                tool_name: Some("read_email".into()),
                content: big_email_body.clone(),
                duration_ms: Some(30),
            }],
        );

        let t_fs = make_msg(
            "t_fs",
            ChatRole::Tool,
            vec![MessagePart::ToolResult {
                tool_call_id: Some("cf".into()),
                tool_name: Some("fs_read".into()),
                content: big_file_read.clone(),
                duration_ms: Some(10),
            }],
        );

        let mut fs_img = make_msg(
            "fs_img",
            ChatRole::User,
            vec![MessagePart::Text("Inline image attached from fs_read.".into())],
        );
        fs_img.status_note = true;
        fs_img.attachments.push(mk_img("diagram.png", 1024));

        let mut t1 = make_msg(
            "t1",
            ChatRole::Tool,
            vec![MessagePart::ToolResult {
                tool_call_id: Some("c1".into()),
                tool_name: Some("desktop_observe".into()),
                content: mk_big_observe(1),
                duration_ms: Some(25),
            }],
        );
        t1.attachments.push(mk_img("shot1.jpg", 4096));

        let t2 = make_msg(
            "t2",
            ChatRole::Tool,
            vec![MessagePart::ToolResult {
                tool_call_id: Some("c2".into()),
                tool_name: Some("desktop_list_windows".into()),
                content: json!({
                    "success": true,
                    "count": 20,
                    "total_matched": 20,
                    "monitors": [{"index": 0}],
                    "windows": (0..20).map(|w| json!({"window_id": format!("w{w}"), "title": format!("Window Title {w} Extra Details")})).collect::<Vec<_>>(),
                })
                .to_string(),
                duration_ms: Some(8),
            }],
        );
        let mut shot2 = make_msg(
            "shot2",
            ChatRole::User,
            vec![MessagePart::Text("Desktop view. Use its frame_id.".into())],
        );
        shot2.status_note = true;
        shot2.attachments.push(mk_img("desktop_screenshot.jpg", 4096));

        let t3 = make_msg(
            "t3",
            ChatRole::Tool,
            vec![MessagePart::ToolResult {
                tool_call_id: Some("c3".into()),
                tool_name: Some("desktop_ui_tree".into()),
                content: mk_big_ui_tree(3),
                duration_ms: Some(12),
            }],
        );
        let mut shot3 = make_msg(
            "shot3",
            ChatRole::User,
            vec![MessagePart::Text("Desktop view. Use its frame_id.".into())],
        );
        shot3.status_note = true;
        shot3.attachments.push(mk_img("desktop_screenshot.jpg", 4096));

        let mut u1 = make_msg(
            "u1",
            ChatRole::User,
            vec![MessagePart::Text("Now click Apply".into())],
        );
        u1.attachments.push(mk_img("user_ref.png", 1500));

        let mut history = vec![u0, t0, t_email, t_fs, fs_img, t1, t2, shot2, t3, shot3, u1];
        assert_eq!(count_tool_images_in_history(&history), 4);

        let stats = prune_stale_desktop_history(&mut history, 2, 2);
        assert_eq!(stats.pruned_images, 2);
        assert_eq!(stats.pruned_tool_payloads, 2);
        assert!(stats.saved_chars > 10_000, "saved_chars={}", stats.saved_chars);
        assert_eq!(count_tool_images_in_history(&history), 2);

        // Real user uploads (u0 and u1) and fs_read inline image MUST remain 100% untouched!
        assert_eq!(history[0].attachments.len(), 1);
        assert_eq!(history[0].attachments[0].data.len(), 2048);
        assert_eq!(history[4].attachments.len(), 1);
        assert_eq!(history[10].attachments.len(), 1);
        assert_eq!(history[10].attachments[0].data.len(), 1500);

        // Non-desktop tool results (read_email & fs_read) MUST remain byte-for-byte untouched!
        assert_eq!(history[2].tool_result().unwrap().2, big_email_body);
        assert_eq!(history[3].tool_result().unwrap().2, big_file_read);

        // Older tool results (t0, t1) had images stripped + note appended + JSON compacted!
        assert!(history[1].attachments.is_empty());
        let t0_text = history[1].tool_result().unwrap().2;
        assert!(t0_text.contains(STALE_SCREENSHOT_OMITTED_NOTE));
        let t0_json_line = t0_text.lines().next().unwrap();
        let t0_val: Value = serde_json::from_str(t0_json_line).unwrap();
        assert_eq!(t0_val["pruned"], true);
        assert_eq!(t0_val["success"], true);
        assert_eq!(t0_val["window_id"], "win_0");
        assert_eq!(t0_val["window_title"], "App Window 0");
        assert_eq!(t0_val["frame_id"], "frame_0");
        assert_eq!(t0_val["control_count"], 25);
        assert!(history[1].responses_id.is_none());

        assert!(history[5].attachments.is_empty());
        let t1_text = history[5].tool_result().unwrap().2;
        assert!(t1_text.contains(STALE_SCREENSHOT_OMITTED_NOTE));
        let t1_val: Value = serde_json::from_str(t1_text.lines().next().unwrap()).unwrap();
        assert_eq!(t1_val["pruned"], true);
        assert_eq!(t1_val["window_id"], "obs_win_1");
        assert_eq!(t1_val["window_title"], "Observed App 1");
        assert_eq!(t1_val["frame_id"], "obs_frame_1");
        assert_eq!(t1_val["mark_count"], 35);

        // Latest 2 desktop payloads (t2, t3) and latest 2 tool screenshots (shot2, shot3) stayed verbatim!
        assert!(history[6].tool_result().unwrap().2.contains("\"windows\":["));
        assert_eq!(history[7].attachments.len(), 1);
        assert!(history[8].tool_result().unwrap().2.contains("\"controls\":["));
        assert_eq!(history[9].attachments.len(), 1);

        // Idempotency: calling again does zero extra work and never duplicates the omitted note.
        let second = prune_stale_desktop_history(&mut history, 2, 2);
        assert_eq!(second, DesktopPruneStats::default());
        assert_eq!(
            history[1]
                .tool_result()
                .unwrap()
                .2
                .matches(STALE_SCREENSHOT_OMITTED_NOTE)
                .count(),
            1
        );
    }

    #[test]
    fn long_turn_desktop_checkpoint_only_fires_at_16_images_not_every_iteration() {
        use gestu_storage::models::Attachment;

        let mut history = vec![make_msg(
            "u0",
            ChatRole::User,
            vec![MessagePart::Text("Run marathon desktop workflow".into())],
        )];
        let mut triggers = Vec::new();

        for step in 1..=30usize {
            let mut tool_msg = make_msg(
                &format!("t{step}"),
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some(format!("c{step}")),
                    tool_name: Some("desktop_observe".into()),
                    content: json!({
                        "success": true,
                        "window_id": format!("w{step}"),
                        "window_title": "Benchmark",
                        "frame_id": format!("f{step}"),
                        "mark_count": 30,
                        "marks_legend": (1..=30)
                            .map(|m| format!("[{m}] Button \"Step {step} Control {m}\""))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    })
                    .to_string(),
                    duration_ms: Some(20),
                }],
            );
            tool_msg.attachments.push(Attachment {
                data: "B".repeat(2048),
                mime_type: "image/jpeg".into(),
                file_name: Some("desktop_screenshot.jpg".into()),
                uri: None,
                size_bytes: 2048,
            });
            history.push(tool_msg);

            if let Some(stats) = maybe_checkpoint_desktop_history(&mut history) {
                triggers.push((step, stats));
            }
        }

        // Must fire ONLY at step 16 (16 -> 4) and step 28 (4 + 12 = 16 -> 4), NOT on every iter!
        assert_eq!(triggers.len(), 2, "expected exactly 2 checkpoints: {triggers:?}");
        assert_eq!(triggers[0].0, 16);
        assert_eq!(triggers[0].1.pruned_images, 12);
        assert_eq!(triggers[0].1.pruned_tool_payloads, 12);
        assert_eq!(triggers[1].0, 28);
        assert_eq!(triggers[1].1.pruned_images, 12);
        assert_eq!(triggers[1].1.pruned_tool_payloads, 12);
        // After step 30: 4 kept from step 28 + steps 29, 30 = 6 images in context.
        assert_eq!(count_tool_images_in_history(&history), 6);
    }

    #[test]
    fn resolve_compaction_policy_matches_android_cost_aware_tiers_and_presets() {
        use gestu_storage::settings::CompactionMode;

        let deepseek = service_by_id("deepseek");
        let ds_creds = ServiceCredentials {
            model_id: "deepseek-flash".into(),
            ..Default::default()
        };
        let ds_policy = PromptBudgetArbitrator::resolve_compaction_policy(
            &deepseek,
            &ds_creds,
            1_000_000,
            false,
            CompactionMode::Auto,
        );
        assert_eq!(ds_policy.tier_label, "byok_cheap_cache_1m");
        assert_eq!(ds_policy.trigger_tokens, 650_000);
        assert_eq!(ds_policy.target_tokens, 260_000);

        let gemini = service_by_id("gemini");
        let gp_creds = ServiceCredentials {
            model_id: "gemini-2.5-pro".into(),
            ..Default::default()
        };
        let gp_policy = PromptBudgetArbitrator::resolve_compaction_policy(
            &gemini,
            &gp_creds,
            1_000_000,
            false,
            CompactionMode::Auto,
        );
        assert_eq!(gp_policy.tier_label, "byok_large_window");
        assert_eq!(gp_policy.trigger_tokens, 500_000);

        let anthropic = service_by_id("anthropic");
        let claude_creds = ServiceCredentials {
            model_id: "claude-3-5-sonnet".into(),
            ..Default::default()
        };
        let std_policy = PromptBudgetArbitrator::resolve_compaction_policy(
            &anthropic,
            &claude_creds,
            200_000,
            false,
            CompactionMode::Auto,
        );
        assert_eq!(std_policy.tier_label, "byok_standard_cloud");
        assert_eq!(std_policy.trigger_tokens, 150_000);

        let free_creds = ServiceCredentials {
            model_id: "gestu-free-flash".into(),
            is_free_managed_route: true,
            ..Default::default()
        };
        let free_policy = PromptBudgetArbitrator::resolve_compaction_policy(
            &deepseek,
            &free_creds,
            596_000,
            false,
            CompactionMode::Auto,
        );
        assert_eq!(free_policy.tier_label, "managed_free");
        assert_eq!(free_policy.trigger_tokens, 128_000);

        let agg = PromptBudgetArbitrator::resolve_compaction_policy(
            &deepseek,
            &ds_creds,
            1_000_000,
            false,
            CompactionMode::Aggressive,
        );
        assert_eq!(agg.tier_label, "override_aggressive");
        assert_eq!(agg.trigger_tokens, 100_000);
    }

    fn mk_msg_with_id(id: &str, role: ChatRole, parts: Vec<MessagePart>) -> ChatMessage {
        ChatMessage {
            id: id.to_string(),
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
    fn heartbeat_chat_window_bounds_messages_chars_and_skips_orphaned_tools() {
        let mut history = Vec::new();
        for i in 0..25 {
            history.push(mk_msg_with_id(
                &format!("u-{i}"),
                ChatRole::User,
                vec![MessagePart::Text(format!("Prompt {i}"))],
            ));
            history.push(mk_msg_with_id(
                &format!("a-{i}"),
                ChatRole::Assistant,
                vec![MessagePart::ToolCall {
                    id: format!("c-{i}"),
                    name: "check_email".into(),
                    arguments: "{}".into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                }],
            ));
            history.push(mk_msg_with_id(
                &format!("t-{i}"),
                ChatRole::Tool,
                vec![MessagePart::ToolResult {
                    tool_call_id: Some(format!("c-{i}")),
                    tool_name: Some("check_email".into()),
                    content: "X".repeat(2_000),
                    duration_ms: None,
                }],
            ));
            history.push(mk_msg_with_id(
                &format!("r-{i}"),
                ChatRole::Assistant,
                vec![MessagePart::Text(format!("Report {i}"))],
            ));
        }
        history.push(mk_msg_with_id(
            "u-now",
            ChatRole::User,
            vec![MessagePart::Text("What was that email?".into())],
        ));

        let floor = heartbeat_chat_window_floor_id(&history).expect("must window large heartbeat log");
        let windowed = apply_heartbeat_chat_window(&history, Some(&floor));
        assert!(windowed.len() <= HEARTBEAT_CHAT_PRIOR_MESSAGES + 1);
        assert_eq!(windowed.last().unwrap().id, "u-now");
        assert!(
            !opens_inside_tool_exchange(&windowed[0]),
            "window must never start on an orphaned tool call/result"
        );
    }

    #[test]
    fn story_context_and_tool_result_projection_preserve_cache_and_strip_boilerplate() {
        let mut msgs = vec![
            mk_msg_with_id("u1", ChatRole::User, vec![MessagePart::Text("Turn 1".into())]),
            mk_msg_with_id("a1", ChatRole::Assistant, vec![MessagePart::Text("Reply 1".into())]),
            mk_msg_with_id("u2", ChatRole::User, vec![MessagePart::Text("Turn 2".into())]),
        ];
        let with_story = with_story_context(&msgs, Some("## Story so far\nCast: Alice"));
        assert_eq!(with_story[0].text(), "Turn 1");
        assert!(with_story[2].text().ends_with("## Story so far\nCast: Alice"));

        // Binary attachment skips story context to preserve adapter part order
        msgs[2].attachments.push(gestu_storage::models::Attachment {
            data: "AAAA".into(),
            mime_type: "image/png".into(),
            file_name: Some("photo.png".into()),
            uri: None,
            size_bytes: 4,
        });
        let skipped = with_story_context(&msgs, Some("## Story so far\nCast: Alice"));
        assert_eq!(skipped[2].text(), "Turn 2");

        // Request-only ToolResultProjection strips executed:true & zero-exit shell defaults
        let raw_shell = r#"{"executed":true,"success":true,"exit_code":0,"stdout":"ok","stderr":"","timed_out":false,"shell_died":false}"#;
        let projected = crate::messages::project_tool_result_for_model(raw_shell, Some("execute_shell_command"));
        let val: serde_json::Value = serde_json::from_str(&projected).unwrap();
        assert!(val.get("executed").is_none());
        assert!(val.get("stderr").is_none());
        assert!(val.get("timed_out").is_none());
        assert!(val.get("shell_died").is_none());
        assert_eq!(val["stdout"], "ok");
    }
}
