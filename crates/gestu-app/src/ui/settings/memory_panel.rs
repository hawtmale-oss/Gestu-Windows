//! One reviewed entry at a time for saved facts and daily notes.
use super::SettingsInputs;
use super::components::{action_pill, action_pill_icon, themed_textarea_box};
use crate::icons::IconName;
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::turn_runtime::{read_recover, write_recover};
use crate::ui::tokens::GestuRadius;
use gestu_llm::prompt::{
    LOCAL_MEMORY_BUDGET_CHARS, REMOTE_MEMORY_BUDGET_CHARS, memory_key_overlaps_skill,
};
use gestu_storage::memory::{
    DailyMemoryEntry, MemoryChange, MemoryConsentQueueStore, MemoryRecord, QueuedMemoryProposal,
};
use gestu_storage::models::{MemoryCategory, MemoryEntry};
use gestu_tools::common::MAX_MEMORY_TOOL_CONTENT_CHARS;
use gestu_tools::skills::render_skill_markdown;
use gpui_kit::component::input::Textarea;
use gpui_kit::{Div, Focusable as _, FontWeight, ParentElement, Styled, div, px};
use std::sync::Arc;

const PAGE: usize = 25;

#[cfg(test)]
mod consent_tests {
    use super::*;
    use gestu_storage::settings::AppSettings;

    #[test]
    fn consent_parity_save_button_tracks_memory_and_the_originating_tool() {
        let s = AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
        s.set_memory_enabled(true);
        s.set_memory_writes_enabled(true);
        assert!(can_save_proposal(&s, Some("memory_learn")));
        s.set_tool_enabled("memory_learn", false);
        assert!(!can_save_proposal(&s, Some("memory_learn")));
        assert!(!can_save_proposal(&s, Some("other")));
        s.set_tool_enabled("memory_store", false);
        assert!(!can_save_proposal(&s, None));
        s.set_tool_enabled("memory_store", true);
        s.set_memory_writes_enabled(false);
        assert!(!can_save_proposal(&s, Some("memory_store")));
        s.set_memory_enabled(false);
        s.set_memory_writes_enabled(true);
        assert!(!can_save_proposal(&s, Some("memory_store")));
    }

    #[test]
    fn memory_edit_gate_relocks_when_canceled_entitlement_passes_expiry() {
        use gestu_llm::pro::{
            MILLIS_PER_DAY, ProEntitlement, ProFeature, ProPlan, is_feature_locked,
        };
        use gestu_storage::settings::KEY_PRO_ENTITLEMENT;

        let s = AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
        let now = 1_766_000_000_000i64;
        let period_end = now + MILLIS_PER_DAY;
        let ent = ProEntitlement {
            allowed: true,
            plan: ProPlan::Lite,
            status: "canceled".to_string(),
            expires_at_epoch_ms: Some(period_end),
            ..Default::default()
        };
        s.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());

        assert!(!is_feature_locked(
            ProFeature::MemoryManagement,
            &s,
            period_end - 1
        ));
        assert!(is_feature_locked(
            ProFeature::MemoryManagement,
            &s,
            period_end
        ));
    }
}

fn can_save_proposal(settings: &gestu_storage::settings::AppSettings, tool: Option<&str>) -> bool {
    let name = tool.unwrap_or("memory_store");
    matches!(name, "memory_store" | "memory_learn")
        && settings.is_memory_writes_enabled()
        && settings.is_tool_enabled(name, true)
}

#[derive(Default)]
pub(super) struct MemoryPanel {
    editing: Option<MemoryRecord>,
    confirming: Option<MemoryRecord>,
    notice: Option<(String, bool)>,
    extra_daily: usize,
}

impl MemoryPanel {
    fn finish(&mut self, result: Result<(), &'static str>, success: impl Into<String>) {
        match result {
            Ok(()) => {
                self.editing = None;
                self.confirming = None;
                self.notice = Some((success.into(), false));
            }
            Err(msg) => self.notice = Some((msg.to_string(), true)),
        }
    }
}

fn is_empty_daily_stub(entry: &DailyMemoryEntry) -> bool {
    let t = entry.content.trim();
    if t.is_empty() {
        return true;
    }
    // Catch bare timestamp stubs like "2026-12-03 19:58 EST:" with no body after the colon.
    t.len() <= 28 && t.ends_with(':')
}

fn find_overlapping_skill_id(entry: &MemoryEntry, enabled_skills: &[String]) -> Option<String> {
    if entry.category == MemoryCategory::Preference {
        return None;
    }
    let lower = entry.content.to_ascii_lowercase();
    for sid in enabled_skills {
        if memory_key_overlaps_skill(&entry.key, sid)
            || lower.contains(&format!("skill {sid}"))
            || lower.contains(&format!("/{sid}"))
        {
            return Some(sid.clone());
        }
    }
    None
}

pub(super) fn rows(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    saved: Vec<MemoryEntry>,
    daily: Vec<DailyMemoryEntry>,
    pending: Vec<QueuedMemoryProposal>,
) -> Div {
    let mut list = div().w_full().min_w_0().flex().flex_col().gap(px(10.));
    let panel = &inputs.memory_panel;
    let (notice, limit) = {
        let state = read_recover(panel);
        (state.notice.clone(), PAGE + state.extra_daily)
    };
    if let Some((message, bad)) = notice {
        list = list.child(
            div()
                .text_size(px(13.))
                .text_color(argb_to_hsla(if bad {
                    palette.error
                } else {
                    palette.primary
                }))
                .child(message),
        );
    }

    if !pending.is_empty() {
        list = list.child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Review suggested memories"),
        );
        let hint = if ctrl.settings.is_memory_writes_enabled() {
            "Background tasks suggested these changes. Only saved items are used in future chats."
        } else {
            "Saving is paused. You can still discard suggestions without enabling memory."
        };
        list = list.child(
            div()
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(hint),
        );
        for proposal in pending.into_iter().rev() {
            list = list.child(proposal_row(ctrl, palette, inputs, proposal));
        }
    }

    let enabled_skills = ctrl.skills.enabled_skill_ids();
    let saved_chars: usize = saved
        .iter()
        .map(|m| m.key.len() + m.content.len() + 24)
        .sum();
    let saved_tokens = saved_chars.div_ceil(4);
    let skill_index_tokens = (enabled_skills.len() * 96).div_ceil(4);
    let oversized_count = saved
        .iter()
        .filter(|m| m.content.chars().count() > MAX_MEMORY_TOOL_CONTENT_CHARS)
        .count();
    let duplicate_keys: Vec<String> = saved
        .iter()
        .filter(|m| find_overlapping_skill_id(m, &enabled_skills).is_some())
        .map(|m| m.key.clone())
        .collect();
    let empty_daily: Vec<DailyMemoryEntry> = daily
        .iter()
        .filter(|d| is_empty_daily_stub(d))
        .cloned()
        .collect();
    let has_hygiene_flags =
        oversized_count > 0 || !duplicate_keys.is_empty() || !empty_daily.is_empty();

    if !saved.is_empty() || !daily.is_empty() {
        let mut audit_banner = div()
            .w_full()
            .min_w_0()
            .p(px(12.))
            .rounded(px(GestuRadius::CONTROL))
            .border_1()
            .border_color(if has_hygiene_flags {
                argb_to_hsla(palette.secondary)
            } else {
                hairline(palette)
            })
            .bg(argb_to_hsla(palette.surface_container))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(format!(
                        "Context Footprint: {} memories (~{} tok; cap {} remote / {} local) · {} active skills (~{} tok index)",
                        saved.len(),
                        saved_tokens,
                        REMOTE_MEMORY_BUDGET_CHARS / 4,
                        LOCAL_MEMORY_BUDGET_CHARS / 4,
                        enabled_skills.len(),
                        skill_index_tokens,
                    )),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(if has_hygiene_flags {
                        format!(
                            "Hygiene audit: {} verbose (>{MAX_MEMORY_TOOL_CONTENT_CHARS} chars) · {} overlapping a skill · {} empty daily stub{}. Move playbooks to Skills (0 always-on tokens) so memories stay concise.",
                            oversized_count,
                            duplicate_keys.len(),
                            empty_daily.len(),
                            if empty_daily.len() == 1 { "" } else { "s" },
                        )
                    } else {
                        "Healthy 3-tier split: all saved memories are concise (<= 220 chars) with zero skill duplicates.".to_string()
                    }),
            );

        if !duplicate_keys.is_empty() || !empty_daily.is_empty() {
            let mut bulk_actions = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .pt(px(2.));
            if !duplicate_keys.is_empty() {
                let c = ctrl.clone();
                let st = panel.clone();
                let keys = duplicate_keys.clone();
                let n = keys.len();
                bulk_actions = bulk_actions.child(action_pill_icon(
                    "memory-dedupe-skills",
                    Some(IconName::Trash),
                    format!("Remove Skill Duplicates ({n})"),
                    false,
                    true,
                    palette,
                    move |_, cx| {
                        let mut removed = 0usize;
                        for k in &keys {
                            if c.memory_store.forget(k) {
                                removed += 1;
                            }
                        }
                        write_recover(&st).notice = Some((
                            format!("Removed {removed} memory duplicate(s) already covered by installed skills."),
                            false,
                        ));
                        cx.refresh_windows();
                    },
                ));
            }
            if !empty_daily.is_empty() {
                let c = ctrl.clone();
                let st = panel.clone();
                let stubs = empty_daily.clone();
                let n = stubs.len();
                bulk_actions = bulk_actions.child(action_pill_icon(
                    "memory-prune-empty-daily",
                    Some(IconName::Trash),
                    format!("Prune Empty Logs ({n})"),
                    false,
                    false,
                    palette,
                    move |_, cx| {
                        let mut pruned = 0usize;
                        for stub in &stubs {
                            if c.memory_store
                                .change_record(
                                    &MemoryRecord::Daily(stub.clone()),
                                    MemoryChange::Delete,
                                )
                                .is_ok()
                            {
                                pruned += 1;
                            }
                        }
                        write_recover(&st).notice =
                            Some((format!("Pruned {pruned} empty daily log stub(s)."), false));
                        cx.refresh_windows();
                    },
                ));
            }
            audit_banner = audit_banner.child(bulk_actions);
        }
        list = list.child(audit_banner);
    }

    if daily.is_empty() && saved.is_empty() {
        return list.child(
            div()
                .text_size(px(13.))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("No saved memories or daily entries on this PC."),
        );
    }
    let more = daily.len().saturating_sub(limit);
    for item in saved
        .into_iter()
        .map(MemoryRecord::Saved)
        .chain(daily.into_iter().rev().take(limit).map(MemoryRecord::Daily))
    {
        list = list.child(record_row(ctrl, palette, inputs, item, &enabled_skills));
    }
    if more > 0 {
        let panel = panel.clone();
        list = list.child(action_pill(
            "daily-more",
            format!("Show older entries ({more} more)"),
            false,
            false,
            palette,
            move |_, cx| {
                write_recover(&panel).extra_daily += PAGE;
                cx.refresh_windows();
            },
        ));
    }
    list
}

fn proposal_row(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    proposal: QueuedMemoryProposal,
) -> Div {
    let muted = argb_to_hsla(palette.on_surface_variant);
    let mut card = div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(GestuRadius::CONTROL))
        .border_1()
        .border_color(hairline(palette))
        .bg(argb_to_hsla(palette.surface_container))
        .child(
            div()
                .text_size(px(12.))
                .text_color(muted)
                .child(format!("{:?} · {}", proposal.category, proposal.key)),
        );
    if let Some(old) = &proposal.previous {
        card = card.child(
            div()
                .text_size(px(13.))
                .text_color(muted)
                .child(format!("Previously saved · {}", old.content)),
        );
    }
    card = card.child(
        div()
            .text_size(px(14.))
            .text_color(argb_to_hsla(palette.on_background))
            .child(proposal.content.clone()),
    );
    if let Some(source) = &proposal.source {
        card = card.child(
            div()
                .text_size(px(12.))
                .text_color(muted)
                .child(format!("Suggested source · {source}")),
        );
    }
    let mut actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.));
    let can_save = can_save_proposal(&ctrl.settings, proposal.tool.as_deref());
    if !can_save && ctrl.settings.is_memory_writes_enabled() {
        card = card.child(
            div()
                .text_size(px(12.))
                .text_color(muted)
                .child("The tool that suggested this memory is disabled."),
        );
    }
    for approve in [true, false] {
        if approve && !can_save {
            continue;
        }
        let queue = MemoryConsentQueueStore::new(ctrl.settings.clone());
        let row = proposal.clone();
        let status = inputs.memory_panel.clone();
        let (label, notice) = match (approve, row.previous.is_some()) {
            (true, true) => ("Replace saved memory", "Memory updated."),
            (true, false) => ("Save memory", "Memory saved."),
            (false, _) => ("Discard", "Suggestion discarded."),
        };
        actions = actions.child(action_pill(
            format!("memory-review-{}-{approve}", row.id),
            label,
            approve,
            false,
            palette,
            move |_, cx| {
                // Review checks the same proposal, prior record and current permissions atomically.
                write_recover(&status).notice = Some(match queue.review(&row, approve) {
                    Ok(()) => (notice.into(), false),
                    Err(message) => (message.into(), true),
                });
                cx.refresh_windows();
            },
        ));
    }
    card.child(actions)
}

fn record_row(
    ctrl: &Arc<AppController>,
    p: &GestuPalette,
    inputs: &SettingsInputs,
    item: MemoryRecord,
    enabled_skills: &[String],
) -> Div {
    let (id, title, text, question, deleted, bloat_badge, promote_entry) = match &item {
        MemoryRecord::Saved(m) => {
            let char_len = m.content.chars().count();
            let overlap = find_overlapping_skill_id(m, enabled_skills);
            let mut flags = Vec::new();
            if char_len > MAX_MEMORY_TOOL_CONTENT_CHARS {
                flags.push(format!(
                    "Verbose: {char_len} chars (>{MAX_MEMORY_TOOL_CONTENT_CHARS})"
                ));
            }
            if let Some(sid) = overlap {
                flags.push(format!("Overlaps skill: /{sid}"));
            }
            let badge = (!flags.is_empty()).then(|| flags.join(" · "));
            let can_promote = char_len > MAX_MEMORY_TOOL_CONTENT_CHARS;
            (
                format!("memory-{}", m.key),
                format!(
                    "{:?} · {} · ×{} · {} chars",
                    m.category, m.key, m.hit_count, char_len
                ),
                m.content.clone(),
                "Delete this saved memory from this PC?",
                "Saved memory deleted.",
                badge,
                can_promote.then(|| m.clone()),
            )
        }
        MemoryRecord::Daily(e) => {
            let mut title = format!("Daily log · {}", e.date);
            if !e.tags.is_empty() {
                title.push_str(&format!(" · {}", e.tags.join(", ")));
            }
            (
                format!("daily-{}", e.id),
                title,
                e.content.clone(),
                "Delete only this daily log entry from this PC?",
                "Daily log entry deleted.",
                is_empty_daily_stub(e).then(|| "Empty log stub".to_string()),
                None,
            )
        }
    };
    let panel = &inputs.memory_panel;
    let edit_locked = ctrl.is_feature_locked(gestu_llm::pro::ProFeature::MemoryManagement);
    let (editing, confirming, notice) = {
        let state = read_recover(panel);
        (
            !edit_locked && state.editing.as_ref() == Some(&item),
            state.confirming.as_ref() == Some(&item),
            state.notice.clone(),
        )
    };
    let mut card = div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(GestuRadius::CONTROL))
        .border_1()
        .border_color(if confirming {
            argb_to_hsla(p.error)
        } else {
            hairline(p)
        })
        .bg(argb_to_hsla(p.surface_container))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(p.on_surface_variant))
                        .child(title),
                )
                .children(bloat_badge.map(|b| {
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(p.secondary))
                        .child(b)
                })),
        );
    let mut actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(7.));
    if editing && !confirming {
        card = card.child(themed_textarea_box(
            p,
            Textarea::new(&inputs.memory_edit_input),
        ));
    } else {
        card = card.child(
            div()
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(argb_to_hsla(p.on_background))
                .child(text.clone()),
        );
    }
    if editing || confirming {
        if let Some((message, true)) = notice {
            card = card.child(
                div()
                    .text_size(px(12.))
                    .text_color(argb_to_hsla(p.error))
                    .child(message),
            );
        }
        let cancel = panel.clone();
        let cancel_btn = action_pill(
            format!("{id}-cancel"),
            "Cancel",
            false,
            false,
            p,
            move |_, cx| {
                let mut state = write_recover(&cancel);
                if confirming {
                    state.confirming = None;
                } else {
                    state.editing = None;
                }
                state.notice = None;
                drop(state);
                cx.refresh_windows();
            },
        );
        if confirming {
            let c = ctrl.clone();
            let status = panel.clone();
            card = card.child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(p.on_background))
                    .child(question),
            );
            return card.child(actions.child(cancel_btn).child(action_pill_icon(
                format!("{id}-confirm"),
                Some(IconName::Trash),
                "Confirm delete",
                false,
                true,
                p,
                move |_, cx| {
                    let result = c.memory_store.change_record(&item, MemoryChange::Delete);
                    write_recover(&status).finish(result, deleted);
                    cx.refresh_windows();
                },
            )));
        }
        let c = ctrl.clone();
        let input = inputs.memory_edit_input.clone();
        let status = panel.clone();
        let original = item.clone();
        actions = actions
            .child(action_pill(
                format!("{id}-save"),
                "Save",
                true,
                false,
                p,
                move |_, cx| {
                    if c.is_feature_locked(gestu_llm::pro::ProFeature::MemoryManagement) {
                        let mut state = write_recover(&status);
                        state.editing = None;
                        state.notice = Some((
                            gestu_llm::pro::ProFeature::MemoryManagement.locked_message(),
                            true,
                        ));
                        drop(state);
                        cx.refresh_windows();
                        return;
                    }
                    let value = input.read(cx).value().to_string();
                    let result = c
                        .memory_store
                        .change_record(&original, MemoryChange::Edit(&value));
                    write_recover(&status).finish(result, "Changes saved.");
                    cx.refresh_windows();
                },
            ))
            .child(cancel_btn);
    } else {
        let input = inputs.memory_edit_input.clone();
        let panel = panel.clone();
        let original = item.clone();
        let c_edit = ctrl.clone();
        actions = actions.child(action_pill_icon(
            format!("{id}-edit"),
            Some(if edit_locked {
                IconName::Lock
            } else {
                IconName::Pencil
            }),
            if edit_locked { "Edit · Lite+" } else { "Edit" },
            false,
            false,
            p,
            move |window, cx| {
                if c_edit.is_feature_locked(gestu_llm::pro::ProFeature::MemoryManagement) {
                    write_recover(&panel).notice = Some((
                        gestu_llm::pro::ProFeature::MemoryManagement.locked_message(),
                        true,
                    ));
                    cx.refresh_windows();
                    return;
                }
                input.update(cx, |s, c| s.set_value(text.clone(), window, c));
                let mut state = write_recover(&panel);
                state.editing = Some(original.clone());
                state.confirming = None;
                state.notice = None;
                drop(state);
                input.read(cx).focus_handle(cx).focus(window, cx);
                cx.refresh_windows();
            },
        ));
        if let Some(mem) = promote_entry {
            let c_prom = ctrl.clone();
            let panel_prom = inputs.memory_panel.clone();
            actions = actions.child(action_pill_icon(
                format!("{id}-promote-skill"),
                Some(IconName::WandSparkles),
                "Move to Skill",
                false,
                false,
                p,
                move |_, cx| {
                    let desc_preview: String = mem
                        .content
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(120)
                        .collect();
                    let trigger = mem.key.replace('_', " ");
                    let res =
                        render_skill_markdown(&mem.key, &desc_preview, &[trigger], &mem.content)
                            .and_then(|md| c_prom.skills.install_skill(&md));
                    match res {
                        Ok(sk) => {
                            let _ = c_prom.memory_store.forget(&mem.key);
                            write_recover(&panel_prom).notice = Some((
                                format!(
                                    "Moved '{}' to on-demand skill '/{}' (0 always-on tokens).",
                                    mem.key, sk.id
                                ),
                                false,
                            ));
                        }
                        Err(e) => {
                            write_recover(&panel_prom).notice =
                                Some((format!("Could not promote to skill: {e}"), true));
                        }
                    }
                    cx.refresh_windows();
                },
            ));
        }
    }
    let request = panel.clone();
    card.child(actions.child(action_pill_icon(
        format!("{id}-delete"),
        Some(IconName::Trash),
        "Delete",
        false,
        true,
        p,
        move |_, cx| {
            let mut state = write_recover(&request);
            state.confirming = Some(item.clone());
            state.notice = None;
            drop(state);
            cx.refresh_windows();
        },
    )))
}
