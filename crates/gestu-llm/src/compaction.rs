use std::collections::VecDeque;

use chrono::Utc;
use gestu_storage::models::{ChatMessage, ChatRole, MessagePart};
use uuid::Uuid;

use crate::catalog::ServiceDef;
use crate::local_llama::DEFAULT_CONTEXT_TOKENS;
use crate::stream::{ServiceCredentials, ToolSchema};

/// Token density for structured JSON, tool definitions, code, and technical output.
pub const STRUCTURED_CHARS_PER_TOKEN: f64 = 2.0;

/// Token density for natural language prose and conversational turn text.
pub const PROSE_CHARS_PER_TOKEN: f64 = 3.5;

pub const LOCAL_OUTPUT_RESERVE_TOKENS: usize = 512;
pub const REMOTE_OUTPUT_RESERVE_TOKENS: usize = 1_024;

/// Estimated token cost per image attachment (projector tokens are independent of text length).
pub const IMAGE_TOKEN_ESTIMATE: usize = 1_100;

/// Proactive compaction threshold for managed/input-capped routes (80%).
pub const MANAGED_COMPACTION_THRESHOLD: f64 = 0.80;

/// Compaction threshold for local GGUF / on-device inference (85%).
pub const LOCAL_COMPACTION_THRESHOLD: f64 = 0.85;

/// Compaction threshold for general remote providers (87%).
pub const REMOTE_COMPACTION_THRESHOLD: f64 = 0.87;

/// Fraction of available input budget kept after compaction so prefix caches stay warm.
pub const CONTEXT_RETENTION_RATIO: f64 = 0.80;

/// Number of recent user exchanges kept verbatim when compacting history.
pub const COMPACTION_KEEP_RECENT: usize = 4;

/// Max Unicode scalar values kept per historic tool result during soft pruning.
pub const HISTORIC_TOOL_RESULT_MAX_CHARS: usize = 500;

/// Max Unicode scalar values kept per tool output when building a compaction digest.
pub const COMPACTION_TRANSCRIPT_TOOL_MAX_CHARS: usize = 1_500;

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
                        } if content.chars().count() > max_chars => {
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

    /// Estimates tokens occupied by a single `ChatMessage` (text, reasoning, tool calls/results,
    /// image attachments, and wire JSON framing).
    pub fn estimate_message_tokens(msg: &ChatMessage) -> usize {
        let mut tokens = Self::estimate_tokens(
            &" ".repeat(MESSAGE_JSON_OVERHEAD_CHARS),
            true,
        );
        for part in &msg.parts {
            match part {
                MessagePart::Text(t) => {
                    let structured = t.trim_start().starts_with('{') || t.contains("```");
                    tokens += Self::estimate_tokens(t, structured);
                }
                MessagePart::Reasoning(r) => {
                    tokens += Self::estimate_tokens(r, false);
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

    /// Removes only the `## Dynamic UI` section (up to the next `\n## ` heading) when cloud UI
    /// instructions are present on a local prompt, preserving tail sections (`## Pinned Notes`,
    /// `## Your Memories`, `## Active Skill`).
    pub fn strip_dynamic_ui_section(system_prompt: Option<&str>) -> Option<String> {
        let prompt = system_prompt?;
        if !prompt.contains("gestu-ui") {
            return Some(prompt.to_string());
        }
        let Some(start_idx) = prompt.find("## Dynamic UI") else {
            return Some(prompt.to_string());
        };
        let after_start = start_idx + "## Dynamic UI".len();
        let cleaned = if let Some(rel_next) = prompt[after_start..].find("\n## ") {
            let next_section = after_start + rel_next;
            format!(
                "{}\n\n{}",
                prompt[..start_idx].trim_end(),
                prompt[next_section + 1..].trim_start()
            )
        } else {
            prompt[..start_idx].trim_end().to_string()
        };
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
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
        if let Some(limit) = service.request_input_token_limit {
            return limit;
        }
        let m = credentials.model_id.trim().to_ascii_lowercase();
        if m.contains("gemini") {
            1_000_000
        } else if m.contains("claude")
            || service.id == "anthropic"
            || m.contains("gpt-4.1")
            || m.contains("gpt-5")
            || m.contains("gpt-6")
        {
            200_000
        } else {
            DEFAULT_REMOTE_CONTEXT_WINDOW
        }
    }

    /// Returns the proactive compaction trigger threshold (80% managed, 85% local, 87% remote).
    pub fn compaction_threshold_for(
        service: &ServiceDef,
        credentials: &ServiceCredentials,
    ) -> f64 {
        if credentials.is_managed_route
            || credentials.is_free_managed_route
            || service.request_input_token_limit.is_some()
        {
            MANAGED_COMPACTION_THRESHOLD
        } else if service.is_on_device {
            LOCAL_COMPACTION_THRESHOLD
        } else {
            REMOTE_COMPACTION_THRESHOLD
        }
    }

    /// Checks whether `messages` + `system_prompt` + `tools` exceed `threshold_ratio` of the
    /// available input window (`context_window - reserve`) and applies progressive pruning and
    /// history compaction so requests never overflow model context.
    pub fn compact_history_if_needed(
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
        context_window: usize,
        threshold_ratio: f64,
        is_local: bool,
    ) -> CompactionResult {
        let window = context_window.max(1_024);
        let reserve = if is_local {
            LOCAL_OUTPUT_RESERVE_TOKENS.min(window / 4)
        } else {
            REMOTE_OUTPUT_RESERVE_TOKENS.min(window / 4)
        };
        let available_input = window.saturating_sub(reserve).max(512);
        let trigger_tokens = ((available_input as f64) * threshold_ratio.clamp(0.5, 0.98)) as usize;
        let retention_target = ((available_input as f64) * CONTEXT_RETENTION_RATIO) as usize;

        let effective_prompt = if is_local {
            Self::strip_dynamic_ui_section(system_prompt)
        } else {
            system_prompt.map(ToString::to_string)
        };
        let prompt_tokens = effective_prompt
            .as_deref()
            .map(|p| Self::estimate_tokens(p, false))
            .unwrap_or(0);
        let tool_tokens = Self::estimate_tool_schemas_tokens(tools);
        let overhead_tokens = prompt_tokens + tool_tokens;

        let history_tokens_before: usize =
            messages.iter().map(Self::estimate_message_tokens).sum();
        let total_before = overhead_tokens + history_tokens_before;

        if total_before <= trigger_tokens {
            return CompactionResult {
                messages: messages.to_vec(),
                system_prompt: effective_prompt,
                estimated_tokens_before: total_before,
                estimated_tokens_after: total_before,
                pruned_tool_results: 0,
                dropped_messages: 0,
                compacted: false,
            };
        }

        // Stage 1: soft-prune historic tool results first without dropping any conversation turn.
        let (pruned_msgs, pruned_count) = ToolResultPruner::prune_historic_tool_results(
            messages,
            1,
            HISTORIC_TOOL_RESULT_MAX_CHARS,
        );
        let after_prune_total = overhead_tokens
            + pruned_msgs
                .iter()
                .map(Self::estimate_message_tokens)
                .sum::<usize>();
        if after_prune_total <= trigger_tokens {
            return CompactionResult {
                messages: pruned_msgs,
                system_prompt: effective_prompt,
                estimated_tokens_before: total_before,
                estimated_tokens_after: after_prune_total,
                pruned_tool_results: pruned_count,
                dropped_messages: 0,
                compacted: true,
            };
        }

        // Stage 2: compact older exchanges into a concise deterministic summary while retaining
        // recent user exchanges intact (never splitting tool call/result pairs).
        let history_budget = retention_target.saturating_sub(overhead_tokens);
        let segments = split_into_user_segments(&pruned_msgs);
        if segments.len() <= 1 {
            // Only one active exchange; return soft-pruned history (never drop the current user turn).
            return CompactionResult {
                messages: pruned_msgs,
                system_prompt: effective_prompt,
                estimated_tokens_before: total_before,
                estimated_tokens_after: after_prune_total,
                pruned_tool_results: pruned_count,
                dropped_messages: 0,
                compacted: pruned_count > 0,
            };
        }

        // Decide how many trailing segments to keep verbatim (at least 1, up to COMPACTION_KEEP_RECENT).
        let mut kept_segments: VecDeque<&[ChatMessage]> = VecDeque::new();
        let mut kept_tokens = 0usize;
        let summary_reserve = (history_budget / 4).min(800);
        let verbatim_budget = history_budget.saturating_sub(summary_reserve);

        for seg in segments.iter().rev() {
            let seg_tokens: usize = seg.iter().map(Self::estimate_message_tokens).sum();
            let would_exceed = kept_tokens + seg_tokens > verbatim_budget;
            let hit_recent_cap = kept_segments.len() >= COMPACTION_KEEP_RECENT;
            if !kept_segments.is_empty() && (would_exceed || hit_recent_cap) {
                break;
            }
            kept_segments.push_front(seg);
            kept_tokens += seg_tokens;
        }

        let dropped_segment_count = segments.len().saturating_sub(kept_segments.len());
        if dropped_segment_count == 0 {
            return CompactionResult {
                messages: pruned_msgs,
                system_prompt: effective_prompt,
                estimated_tokens_before: total_before,
                estimated_tokens_after: after_prune_total,
                pruned_tool_results: pruned_count,
                dropped_messages: 0,
                compacted: pruned_count > 0,
            };
        }

        let dropped_slice: Vec<&ChatMessage> = segments[..dropped_segment_count]
            .iter()
            .flat_map(|s| s.iter())
            .collect();
        let dropped_messages = dropped_slice.len();

        let remaining_for_summary_chars = history_budget
            .saturating_sub(kept_tokens)
            .min(1_000)
            .saturating_mul(3);
        let mut final_messages = Vec::with_capacity(
            1 + kept_segments.iter().map(|s| s.len()).sum::<usize>(),
        );
        if remaining_for_summary_chars >= 120 {
            let summary_text = build_deterministic_compaction_summary(
                &dropped_slice,
                remaining_for_summary_chars,
            );
            final_messages.push(ChatMessage {
                id: format!("compaction-{}", Uuid::new_v4()),
                role: ChatRole::User,
                parts: vec![MessagePart::Text(summary_text)],
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: true,
                responses_id: None,
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            });
        }
        for seg in kept_segments {
            final_messages.extend(seg.iter().cloned());
        }

        let after_total = overhead_tokens
            + final_messages
                .iter()
                .map(Self::estimate_message_tokens)
                .sum::<usize>();

        CompactionResult {
            messages: final_messages,
            system_prompt: effective_prompt,
            estimated_tokens_before: total_before,
            estimated_tokens_after: after_total,
            pruned_tool_results: pruned_count,
            dropped_messages,
            compacted: true,
        }
    }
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
    fn strip_dynamic_ui_preserves_tail_sections() {
        let prompt = "## Identity\nYou are Gestu.\n\n## Dynamic UI\nUse ```gestu-ui``` blocks.\n\n## Pinned Notes\nBuy milk.";
        let stripped = PromptBudgetArbitrator::strip_dynamic_ui_section(Some(prompt)).unwrap();
        assert!(stripped.contains("## Identity"));
        assert!(!stripped.contains("## Dynamic UI"));
        assert!(stripped.contains("## Pinned Notes"));
        assert!(stripped.contains("Buy milk."));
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

        assert!((PromptBudgetArbitrator::compaction_threshold_for(&meta, &plain) - 0.80).abs() < 1e-6);
        assert!((PromptBudgetArbitrator::compaction_threshold_for(&openai, &managed) - 0.80).abs() < 1e-6);
        assert!((PromptBudgetArbitrator::compaction_threshold_for(&openai, &free_managed) - 0.80).abs() < 1e-6);
        assert!((PromptBudgetArbitrator::compaction_threshold_for(&litert, &plain) - 0.85).abs() < 1e-6);
        assert!((PromptBudgetArbitrator::compaction_threshold_for(&openai, &plain) - 0.87).abs() < 1e-6);
    }

    #[test]
    fn compaction_soft_prunes_old_tool_results_first_then_compacts_old_turns() {
        // Build 6 exchanges where exchange 1 has a giant tool output.
        let mut history = Vec::new();
        for i in 0..6 {
            history.push(make_msg(
                &format!("u{i}"),
                ChatRole::User,
                vec![MessagePart::Text(format!("Question {i}: {}", "hello world ".repeat(40)))],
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
                vec![MessagePart::Text(format!("Answer {i}: {}", "details here ".repeat(40)))],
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
        assert!(hard.messages.iter().any(|m| m.text().contains("Question 5:")));
        assert!(hard.messages.iter().any(|m| m.text().contains("Answer 5:")));
        // Summary note carries compacted earlier turns.
        assert!(hard.messages[0].text().contains("Earlier conversation compacted"));
    }
}
