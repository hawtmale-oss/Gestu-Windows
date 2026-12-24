//! Right-side Subagent Conversations panel scoped to the active chat.
//! Displays all subagents spawned in the current conversation with live tool
//! activity, streaming output, full multi-turn transcripts, and direct follow-up input.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use gestu_storage::models::{ChatMessage, ChatRole, MessagePart};
use gestu_tools::subagent::{SubagentConversationSnapshot, SubagentManager, SubagentState};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    AnyElement, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use super::composer::icon_button;
use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::turn_runtime::{lock_recover, read_recover};
use crate::ui::markdown::{MarkdownRenderOptions, render_markdown_with_options};
use crate::ui::tokens::{
    CalloutTone, EmbossedVariant, GestuRadius, GestuSemantics, bar_hairline, callout_box,
    card_plate, embossed_button, embossed_chip, recessed_well, section_icon_tile,
    style_embossed_surface,
};

pub(super) const KEY: &str = "chat_subagent_panel";
pub const WIDTH: f32 = 440.;

fn selected_map() -> &'static Mutex<HashMap<String, String>> {
    static MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dismissed_convs() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn selected_agent_for(conv_id: &str) -> Option<String> {
    lock_recover(selected_map()).get(conv_id).cloned()
}

pub fn select_agent(conv_id: &str, agent_id: &str) {
    lock_recover(selected_map()).insert(conv_id.to_string(), agent_id.to_string());
}

pub fn enabled(ctrl: &AppController) -> bool {
    ctrl.settings.raw().get_bool(KEY).unwrap_or(false)
}

pub fn show(ctrl: &AppController, open: bool) {
    ctrl.set_composer_menu(None);
    ctrl.settings.raw().put_bool(super::work::KEY, false);
    let cid = read_recover(&ctrl.current_conversation_id).clone();
    if open {
        lock_recover(dismissed_convs()).remove(&cid);
        if super::workspace::panel(*read_recover(&ctrl.active_route)) {
            super::workspace::open(ctrl, crate::state::AppRoute::Chat);
        }
        ctrl.today_drawer_open.store(false, Ordering::SeqCst);
        ctrl.side_chat_set_open(false);
    } else {
        lock_recover(dismissed_convs()).insert(cid);
    }
    ctrl.settings.raw().put_bool(KEY, open);
}

/// Opens the right-side Agents panel focused directly on a specific subagent's conversation.
pub fn open_for_agent(ctrl: &AppController, conv_id: &str, agent_id: &str) {
    select_agent(conv_id, agent_id);
    show(ctrl, true);
}

/// Automatically reveals the right-side Subagent Conversations panel when a subagent spawns
/// in the currently visible chat, unless another right panel is open or the user closed it.
pub fn auto_open_on_spawn(ctrl: &AppController, conv_id: &str, agent_id: &str) {
    if *read_recover(&ctrl.current_conversation_id) != conv_id {
        return;
    }
    if *read_recover(&ctrl.active_route) != crate::state::AppRoute::Chat {
        return;
    }
    if super::work::enabled(ctrl)
        || ctrl.today_drawer_open.load(Ordering::SeqCst)
        || ctrl.side_chat_is_open()
    {
        return;
    }
    if lock_recover(dismissed_convs()).contains(conv_id) {
        return;
    }
    {
        let mut sel = lock_recover(selected_map());
        sel.entry(conv_id.to_string())
            .or_insert_with(|| agent_id.to_string());
    }
    if !enabled(ctrl) {
        ctrl.settings.raw().put_bool(KEY, true);
    }
}

pub fn visible(ctrl: &AppController, width: f32) -> bool {
    (enabled(ctrl) || super::work::enabled(ctrl))
        && !(width >= 1180. && ctrl.today_drawer_open.load(Ordering::SeqCst))
        && !(width >= 960. && ctrl.side_chat_is_open())
}

pub fn docked(width: f32) -> bool {
    width >= 1020.
}

pub fn panel_width(ctrl: &AppController, win_width_px: f32) -> f32 {
    if super::work::enabled(ctrl) {
        return 320.0_f32.min((win_width_px - 24.0).max(260.0));
    }
    if docked(win_width_px) {
        (win_width_px * 0.42).clamp(400.0, 620.0)
    } else {
        (win_width_px - 24.0).clamp(320.0, 520.0)
    }
}

pub fn toggle_button(
    ctrl: &Arc<AppController>,
    p: &GestuPalette,
    label: bool,
    open: bool,
) -> AnyElement {
    let cid = read_recover(&ctrl.current_conversation_id).clone();
    let running = SubagentManager::global()
        .active_running()
        .into_iter()
        .filter(|r| r.parent_conversation_id.as_deref() == Some(cid.as_str()))
        .count();
    let c = ctrl.clone();
    let variant = if open {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Neutral
    };
    let text_label = if running > 0 {
        format!("Agents · {running}")
    } else {
        "Agents".to_string()
    };
    let base = div()
        .id("toggle-subagents")
        .flex_shrink_0()
        .flex()
        .items_center()
        .h(px(32.))
        .px(px(10.))
        .gap(px(6.))
        .rounded(px(GestuRadius::PILL))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .on_click(move |_, _, cx| {
            show(&c, !open);
            cx.refresh_windows()
        })
        .child(icon(
            IconName::Bot,
            px(15.),
            argb_to_hsla(if open {
                p.on_secondary_container
            } else {
                p.primary
            }),
        ))
        .when(label, |b| b.child(text_label))
        .when(!label && running > 0, |b| b.child(running.to_string()));
    style_embossed_surface(base, variant, p, false).into_any_element()
}

fn clip_preview(text: &str, max_chars: usize) -> String {
    let single = text.trim();
    if single.chars().count() <= max_chars {
        single.to_string()
    } else {
        let head: String = single.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

fn status_color(status: &SubagentState, p: &GestuPalette) -> u32 {
    let sem = GestuSemantics::for_palette(p);
    match status {
        SubagentState::Running => p.primary,
        SubagentState::Completed => sem.status_ok,
        SubagentState::Failed => p.error,
        SubagentState::Killed => p.on_surface_variant,
    }
}

fn status_str_color(status: &str, p: &GestuPalette) -> u32 {
    let sem = GestuSemantics::for_palette(p);
    match status {
        "running" => p.primary,
        "completed" => sem.status_ok,
        "failed" => p.error,
        _ => p.on_surface_variant,
    }
}

fn render_conversation_message(
    agent_id: &str,
    msg: &ChatMessage,
    idx: usize,
    p: &GestuPalette,
    md_opts: &MarkdownRenderOptions,
) -> Option<AnyElement> {
    match msg.role {
        ChatRole::User => {
            let text = msg.text();
            if text.trim().is_empty() {
                return None;
            }
            let label = if idx == 0 { "Task Prompt" } else { "Follow-up" };
            Some(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(GestuRadius::CONTROL))
                    .bg(argb_alpha(p.primary, 0.10))
                    .border_1()
                    .border_color(argb_alpha(p.primary, 0.24))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(p.primary))
                            .child(label),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(argb_to_hsla(p.on_background))
                            .child(clip_preview(&text, 1_600)),
                    )
                    .into_any_element(),
            )
        }
        ChatRole::Assistant => {
            let mut children: Vec<AnyElement> = Vec::new();
            let mut reasoning_buf = String::new();
            let mut text_buf = String::new();
            let mut tool_calls: Vec<(String, String)> = Vec::new();

            for part in &msg.parts {
                match part {
                    MessagePart::Reasoning(r) if !r.trim().is_empty() => {
                        if !reasoning_buf.is_empty() {
                            reasoning_buf.push('\n');
                        }
                        reasoning_buf.push_str(r.trim());
                    }
                    MessagePart::Text(t) if !t.trim().is_empty() => {
                        if !text_buf.is_empty() {
                            text_buf.push('\n');
                        }
                        text_buf.push_str(t.trim());
                    }
                    MessagePart::ToolCall {
                        name, arguments, ..
                    } => {
                        tool_calls.push((name.clone(), clip_preview(arguments, 110)));
                    }
                    _ => {}
                }
            }

            if !reasoning_buf.is_empty() {
                children.push(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_alpha(p.surface_container_high, 0.55))
                        .border_1()
                        .border_color(hairline(p))
                        .text_size(px(11.5))
                        .italic()
                        .line_height(px(16.5))
                        .text_color(argb_to_hsla(p.on_surface_variant))
                        .child(clip_preview(&reasoning_buf, 360))
                        .into_any_element(),
                );
            }

            if !tool_calls.is_empty() {
                let mut calls_col = div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for (name, arg_preview) in tool_calls {
                    calls_col = calls_col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(p.surface_container))
                            .border_1()
                            .border_color(hairline(p))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(icon(IconName::Wrench, px(12.0), argb_to_hsla(p.primary)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .font_family("JetBrains Mono")
                                    .text_color(argb_to_hsla(p.on_background))
                                    .child(name),
                            )
                            .when(!arg_preview.is_empty() && arg_preview != "{}", |el| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .font_family("JetBrains Mono")
                                        .text_color(argb_to_hsla(p.on_surface_variant))
                                        .child(arg_preview),
                                )
                            }),
                    );
                }
                children.push(calls_col.into_any_element());
            }

            if !text_buf.is_empty() {
                let clipped = clip_preview(&text_buf, 8_000);
                let prefix = format!("sub-{agent_id}-m{idx}");
                let (md_el, _) = render_markdown_with_options(&clipped, p, &prefix, None, md_opts);
                children.push(
                    card_plate(p)
                        .w_full()
                        .min_w_0()
                        .p(px(12.0))
                        .child(md_el)
                        .into_any_element(),
                );
            }

            if children.is_empty() {
                None
            } else {
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .children(children)
                        .into_any_element(),
                )
            }
        }
        ChatRole::Tool => {
            let sem = GestuSemantics::for_palette(p);
            let mut rows: Vec<AnyElement> = Vec::new();
            for part in &msg.parts {
                if let MessagePart::ToolResult {
                    tool_name,
                    content,
                    ..
                } = part
                {
                    let name = tool_name.as_deref().unwrap_or("tool");
                    let failed = content.contains("\"success\":false")
                        || content.starts_with("Error:");
                    let badge_color = if failed { p.error } else { sem.status_ok };
                    let preview = clip_preview(&content.replace(['\r', '\n'], " "), 180);
                    rows.push(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_alpha(
                                if failed { p.error } else { p.surface_container_high },
                                if failed { 0.08 } else { 0.45 },
                            ))
                            .border_1()
                            .border_color(if failed {
                                argb_alpha(p.error, 0.28)
                            } else {
                                hairline(p)
                            })
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(icon(
                                        if failed {
                                            IconName::CircleAlert
                                        } else {
                                            IconName::Check
                                        },
                                        px(11.5),
                                        argb_to_hsla(badge_color),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .font_family("JetBrains Mono")
                                            .text_color(argb_to_hsla(badge_color))
                                            .child(format!(
                                                "{name} · {}",
                                                if failed { "error" } else { "done" }
                                            )),
                                    ),
                            )
                            .when(!preview.is_empty(), |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .font_family("JetBrains Mono")
                                        .text_color(argb_to_hsla(p.on_surface_variant))
                                        .child(preview),
                                )
                            })
                            .into_any_element(),
                    );
                }
            }
            if rows.is_empty() {
                None
            } else {
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(rows)
                        .into_any_element(),
                )
            }
        }
    }
}

fn render_selected_conversation(
    ctrl: &Arc<AppController>,
    snap: &SubagentConversationSnapshot,
    p: &GestuPalette,
    followup_input: &Entity<InputState>,
) -> AnyElement {
    let is_running = snap.status == SubagentState::Running;
    let st_color = status_color(&snap.status, p);
    let secs = snap.elapsed_ms as f64 / 1000.0;
    let mut meta_parts = vec![
        snap.status.as_str().to_string(),
        snap.mode.clone(),
        format!("{:.1}s", secs),
        format!(
            "{} tool{}",
            snap.tool_calls,
            if snap.tool_calls == 1 { "" } else { "s" }
        ),
    ];
    if let Some(m) = snap.model.as_deref().filter(|s| !s.trim().is_empty()) {
        meta_parts.push(m.to_string());
    }
    if let Some(e) = snap.effort.as_deref().filter(|s| !s.trim().is_empty()) {
        meta_parts.push(format!("effort:{e}"));
    }
    if let Some(br) = snap.branch.as_deref().filter(|s| !s.trim().is_empty()) {
        meta_parts.push(br.to_string());
    }

    let stop_ctrl = ctrl.clone();
    let stop_id = snap.agent_id.clone();

    let md_opts = MarkdownRenderOptions::default();
    let mut thread = div()
        .id(SharedString::from(format!("subagent-thread-{}", snap.agent_id)))
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0));

    if snap.messages.is_empty() {
        // Fallback for restored or newly spawned workers before the first message lands.
        if !snap.last_prompt.trim().is_empty() {
            thread = thread.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(GestuRadius::CONTROL))
                    .bg(argb_alpha(p.primary, 0.10))
                    .border_1()
                    .border_color(argb_alpha(p.primary, 0.24))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(p.primary))
                            .child("Task Prompt"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .child(clip_preview(&snap.last_prompt, 1_600)),
                    ),
            );
        }
        if let Some(summary) = snap.last_summary.as_deref().filter(|s| !s.trim().is_empty()) {
            let prefix = format!("sub-{}-summary", snap.agent_id);
            let (md_el, _) = render_markdown_with_options(
                &clip_preview(summary, 8_000),
                p,
                &prefix,
                None,
                &md_opts,
            );
            thread = thread.child(
                card_plate(p)
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .p(px(12.0))
                    .child(md_el),
            );
        }
    } else {
        // Render the newest 80 messages in the subagent's thread so long tool loops stay 60 FPS.
        let total = snap.messages.len();
        let start = total.saturating_sub(80);
        if start > 0 {
            thread = thread.child(
                div()
                    .text_size(px(11.0))
                    .text_color(argb_to_hsla(p.on_surface_variant))
                    .child(format!("Showing latest 80 of {total} steps")),
            );
        }
        for (offset, msg) in snap.messages[start..].iter().enumerate() {
            if let Some(el) =
                render_conversation_message(&snap.agent_id, msg, start + offset, p, &md_opts)
            {
                thread = thread.child(el);
            }
        }
    }

    if is_running {
        let live_label = snap
            .active_tool
            .as_deref()
            .map(|t| format!("Running `{t}`…"))
            .or_else(|| snap.last_activity.clone())
            .unwrap_or_else(|| "Working…".to_string());
        let mut live_card = div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p(px(10.0))
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_alpha(p.primary, 0.08))
            .border_1()
            .border_color(argb_alpha(p.primary, 0.28))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(p.primary))
                    .child(icon(IconName::Sparkles, px(13.0), argb_to_hsla(p.primary)))
                    .child(live_label),
            );
        if !snap.live_streaming_reasoning.trim().is_empty() {
            let tail: String = snap
                .live_streaming_reasoning
                .chars()
                .rev()
                .take(400)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            live_card = live_card.child(
                div()
                    .text_size(px(11.5))
                    .italic()
                    .line_height(px(16.0))
                    .text_color(argb_to_hsla(p.on_surface_variant))
                    .child(tail),
            );
        }
        if !snap.live_streaming_text.trim().is_empty() {
            let prefix = format!("sub-{}-live", snap.agent_id);
            let (md_el, _) = render_markdown_with_options(
                &clip_preview(&snap.live_streaming_text, 6_000),
                p,
                &prefix,
                None,
                &md_opts,
            );
            live_card = live_card.child(md_el);
        }
        thread = thread.child(live_card);
    } else if let Some(err) = snap.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
        thread = thread.child(callout_box(
            CalloutTone::Error,
            Some(IconName::CircleAlert),
            Some(if snap.status == SubagentState::Killed {
                "Subagent stopped"
            } else {
                "Subagent error"
            }),
            err.to_string(),
            p,
        ));
    }

    let send_ctrl = ctrl.clone();
    let send_agent_id = snap.agent_id.clone();
    let send_input = followup_input.clone();

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        // Selected worker metadata sub-header
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(8.0))
                .bg(argb_to_hsla(p.surface_container))
                .border_b_1()
                .border_color(hairline(p))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(p.on_background))
                                .child(snap.role.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(p.on_surface_variant))
                                .child(snap.agent_id.clone()),
                        )
                        .when(is_running, |el| {
                            el.child(
                                embossed_button(
                                    SharedString::from(format!("stop-worker-{}", snap.agent_id)),
                                    "Stop",
                                    Some(IconName::Square),
                                    EmbossedVariant::Danger,
                                    p,
                                    false,
                                )
                                .h(px(24.0))
                                .px(px(8.0))
                                .gap(px(4.0))
                                .rounded(px(GestuRadius::SMALL))
                                .text_size(px(11.0))
                                .on_click(move |_, _, cx| {
                                    let _ = SubagentManager::global().kill(
                                        &stop_id,
                                        false,
                                        &stop_ctrl.data_dir,
                                    );
                                    cx.refresh_windows();
                                }),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(argb_to_hsla(st_color))
                        .child(meta_parts.join(" · ")),
                ),
        )
        // Conversation thread
        .child(thread)
        // Direct follow-up composer for this subagent
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(8.0))
                .bg(argb_to_hsla(p.surface_container))
                .border_t_1()
                .border_color(hairline(p))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(followup_input).cleanable(true)),
                )
                .child(
                    embossed_button(
                        SharedString::from(format!("send-subagent-{}", snap.agent_id)),
                        if is_running { "Busy" } else { "Send" },
                        Some(IconName::ArrowUp),
                        if is_running {
                            EmbossedVariant::Neutral
                        } else {
                            EmbossedVariant::Primary
                        },
                        p,
                        is_running,
                    )
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(GestuRadius::SMALL))
                    .text_size(px(12.0))
                    .when(!is_running, |btn| {
                        btn.on_click(move |_, window, cx| {
                            let text = send_input.read(cx).value().to_string();
                            if !text.trim().is_empty() {
                                send_input.update(cx, |st, c| st.set_value("", window, c));
                                send_ctrl.send_subagent_followup(send_agent_id.clone(), text);
                                cx.refresh_windows();
                            }
                        })
                    }),
                ),
        )
        .into_any_element()
}

pub fn panel(
    ctrl: &Arc<AppController>,
    p: &GestuPalette,
    width: f32,
    followup_input: &Entity<InputState>,
) -> AnyElement {
    if super::work::enabled(ctrl) {
        return super::work::panel(ctrl, p, width);
    }
    let cid = read_recover(&ctrl.current_conversation_id).clone();
    let rows = SubagentManager::global().panel_rows(&cid);
    let rt = ctrl.runtime_for(&cid);
    let automatic = rt.coordinate_agents.load(Ordering::Relaxed);
    let available = ctrl.settings.is_tool_enabled("subagent_spawn", true)
        && ctrl.settings.is_tool_enabled("subagent_status", true);
    let gather = ctrl.clone();
    let has_workers = !rows.is_empty();
    let running = rows.iter().filter(|r| r["status"] == "running").count();
    let c = ctrl.clone();
    let panel_w = panel_width(ctrl, width);

    // Resolve the active subagent tab (explicit user selection, else first running/latest).
    let selected_id: Option<String> = if rows.is_empty() {
        None
    } else {
        let wanted = selected_agent_for(&cid);
        if let Some(ref w) = wanted
            && rows.iter().any(|r| r["agent_id"].as_str() == Some(w.as_str()))
        {
            Some(w.clone())
        } else {
            let fallback = rows[0]["agent_id"].as_str().map(str::to_string);
            if let Some(ref id) = fallback {
                select_agent(&cid, id);
            }
            fallback
        }
    };

    let selected_snapshot = selected_id
        .as_deref()
        .and_then(|id| SubagentManager::global().conversation_snapshot(id));

    let mut root = div()
        .id("subagents-panel")
        .occlude()
        .h_full()
        .flex_shrink_0()
        .w(px(panel_w))
        .when(!docked(width), |e| {
            e.absolute().right_0().top_0().shadow_lg()
        })
        .flex()
        .flex_col()
        .bg(argb_to_hsla(p.surface_container_low))
        .border_l_1()
        .border_color(hairline(p))
        .text_size(px(13.))
        .text_color(argb_to_hsla(p.on_background))
        // Panel Header
        .child(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .h(px(50.))
                        .px(px(12.))
                        .gap(px(6.))
                        .child(section_icon_tile(IconName::Bot, 26.0, 14.0, p))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Agents"),
                        )
                        .when(running > 0, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .bg(argb_alpha(p.primary, 0.14))
                                    .border_1()
                                    .border_color(argb_alpha(p.primary, 0.35))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(p.primary))
                                    .child(format!("{running} live")),
                            )
                        })
                        .when(available, |el| {
                            el.child(
                                embossed_chip(
                                    "agent-mode",
                                    if automatic { "Auto · On" } else { "Auto" },
                                    Some(IconName::Sparkles),
                                    automatic,
                                    false,
                                    p,
                                )
                                .flex_shrink_0()
                                .h(px(26.0))
                                .px(px(8.0))
                                .rounded(px(GestuRadius::SMALL))
                                .text_size(px(11.0))
                                .on_click(move |_, _, cx| {
                                    rt.coordinate_agents.store(!automatic, Ordering::Relaxed);
                                    cx.refresh_windows();
                                }),
                            )
                        })
                        .when(available && has_workers, |el| {
                            let cid_sum = cid.clone();
                            el.child(
                                embossed_button(
                                    "collect-agents",
                                    "Summarize",
                                    Some(IconName::MessageSquare),
                                    EmbossedVariant::Tonal,
                                    p,
                                    false,
                                )
                                .flex_shrink_0()
                                .h(px(26.0))
                                .px(px(8.0))
                                .rounded(px(GestuRadius::SMALL))
                                .text_size(px(11.0))
                                .on_click(move |_, _, cx| {
                                    if *read_recover(&gather.current_conversation_id) == cid_sum {
                                        gather.send_user_message("Collect the latest results from this chat’s agents. Summarize the outcome, changed files and outstanding work here. Do not start new agents.".into());
                                    }
                                    cx.refresh_windows();
                                }),
                            )
                        })
                        .child(icon_button(
                            "close-subagents",
                            IconName::X,
                            p,
                            false,
                            move |_, cx| {
                                show(&c, false);
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(bar_hairline(p)),
        );

    if rows.is_empty() {
        let mut empty = div()
            .flex_1()
            .min_h_0()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0));
        if !available {
            empty = empty.child(callout_box(
                CalloutTone::Warning,
                Some(IconName::Settings2),
                Some("Agent tools disabled"),
                "Enable `subagent_spawn` and `subagent_status` in Settings to run parallel subagents.",
                p,
            ));
        } else {
            empty = empty.child(callout_box(
                CalloutTone::Info,
                Some(IconName::Bot),
                Some("No subagents in this chat yet"),
                "Ask Gestu to delegate work or turn on Auto delegation above. Each spawned subagent's live conversation, tool calls, and replies will appear here.",
                p,
            ));
        }
        return root.child(empty).into_any_element();
    }

    // Worker switcher strip (selectable subagent pills)
    let mut tabs = recessed_well(p)
        .w_full()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(hairline(p))
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(5.0));

    for row in &rows {
        let id = row["agent_id"].as_str().unwrap_or_default().to_owned();
        let role = row["role"].as_str().unwrap_or("Worker").to_owned();
        let st = row["status"].as_str().unwrap_or("running");
        let n = row["tool_calls"].as_u64().unwrap_or(0);
        let secs = row["elapsed_ms"].as_u64().unwrap_or(0) / 1000;
        let is_selected = selected_id.as_deref() == Some(id.as_str());
        let dot_color = status_str_color(st, p);
        let cid_click = cid.clone();
        let id_click = id.clone();

        let chip = div()
            .id(SharedString::from(format!("select-worker-{id}")))
            .cursor_pointer()
            .max_w(px(220.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(GestuRadius::SMALL))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .on_click(move |_, _, cx| {
                select_agent(&cid_click, &id_click);
                cx.refresh_windows();
            })
            .child(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded(px(99.0))
                    .flex_shrink_0()
                    .bg(argb_to_hsla(dot_color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .child(role),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(10.5))
                    .text_color(argb_to_hsla(p.on_surface_variant))
                    .child(format!("{n}·{secs}s")),
            );
        tabs = tabs.child(style_embossed_surface(
            chip,
            if is_selected {
                EmbossedVariant::Tonal
            } else {
                EmbossedVariant::Ghost
            },
            p,
            false,
        ));
    }

    root = root.child(tabs);

    if let Some(snap) = selected_snapshot {
        root = root.child(render_selected_conversation(ctrl, &snap, p, followup_input));
    }

    root.into_any_element()
}
