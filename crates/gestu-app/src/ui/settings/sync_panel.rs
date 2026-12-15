//! Explicit, per-pair choices beside the existing phone pairing card.
use super::{
    SettingsInputs,
    components::{action_pill, card_header, settings_card_with, toggle_row},
    search::card_ids,
};
use crate::{
    icons::IconName,
    personal_sync::{self, Action, Selection, Stores},
    state::{AppController, UiNotification},
    theme::{GestuPalette, argb_to_hsla},
    turn_runtime::{read_recover, write_recover},
};
use gpui_kit::{Div, ParentElement, Styled, div, px};
use std::sync::Arc;

const PAGE: usize = 6;
#[derive(Default)]
pub(super) struct Panel {
    facts: bool,
    page: usize,
}

fn apply(ctrl: &AppController, device: &str, action: Action) {
    if let Err(error) = personal_sync::configure(ctrl, device, action) {
        let message = match error {
            "busy" => "Finish the active conversation first, then try again.",
            "selection_limit" => "You can share up to 64 items. Deselect one to add another.",
            "changed" => "This item changed again. Check both versions before choosing.",
            "pairing_changed" => "The paired phone changed. Check the connection and try again.",
            _ => "Could not save this sync change. Check the pairing and try again.",
        };
        let _ = ctrl
            .ui_tx
            .send(UiNotification::StatusMessage(message.into()));
    }
    let _ = ctrl.ui_tx.send(UiNotification::Refresh);
}

fn note(p: &GestuPalette, text: impl Into<String>) -> Div {
    div()
        .w_full()
        .text_size(px(12.5))
        .text_color(argb_to_hsla(p.on_surface_variant))
        .child(text.into())
}

fn preview(value: &str) -> String {
    let first = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if first.chars().count() > 76 {
        format!("{}…", first.chars().take(75).collect::<String>())
    } else {
        first
    }
}

pub(super) fn render(ctrl: &Arc<AppController>, p: &GestuPalette, inputs: &SettingsInputs) -> Div {
    settings_card_with(p, inputs.is_highlighted(card_ids::DEV_SYNC), |card| {
        let settings = &ctrl.settings;
        let title = "Chat & memory sync";
        let paired = settings.relay_pairing().and_then(|peer| {
            personal_sync::binding(settings, &peer).map(|id| (id, peer.phone_name))
        });
        let Some((device, name)) = paired else {
            let hint = if settings.total_privacy_mode() {
                "Paused by Total Privacy. No chats or memories are shared."
            } else {
                "Off · Choose Pair via relay above to connect a phone. Android 3.0 does not yet request sync."
            };
            return card.child(card_header(IconName::RefreshCw, title, Some(hint), p));
        };
        let policy = personal_sync::current(settings, &device);
        let status = match policy.as_ref() {
            None => format!("Off for {} · Nothing selected", preview(&name)),
            Some(s) if !s.connected => {
                format!("{} · Waiting for a compatible phone", preview(&name))
            }
            Some(s) => format!(
                "{} · {} selected · {} to review",
                preview(&name),
                s.selected.len(),
                s.conflicts.len()
            ),
        };
        let toggle = ctrl.clone();
        let id = device.clone();
        let enabled = policy.is_some();
        let mut card=card.child(toggle_row("sync-phone",Some(IconName::RefreshCw),title,status,enabled,p,move|_,cx|{
            apply(&toggle,&id,if enabled{Action::Disable}else{Action::Enable});
            cx.refresh_windows();
        })).child(note(p,"Choose chats and saved memories to sync. Daily logs, attachments, reasoning and tool results stay private. Windows applies edits automatically and asks you about conflicts."));
        let Some(policy) = policy else {
            return card;
        };
        if !policy.connected {
            card=card.child(note(p,"Android 3.0 supports pairing. Your choices stay on this PC until a phone with sync support requests them."));
        }
        if let Some(issue) = policy.conflicts.first() {
            let review = Stores::new(ctrl).review(&policy, issue);
            let mut actions = div().flex().flex_row().gap(px(8.));
            for phone in [false, true] {
                if phone && !review.available {
                    continue;
                }
                let choice = review.clone();
                let app = ctrl.clone();
                let id = device.clone();
                let caption = match (phone, choice.phone.is_some()) {
                    (false, _) => "Keep PC version",
                    (true, false) => "Accept deletion",
                    (true, true) => "Use phone version",
                };
                actions = actions.child(action_pill(
                    format!("sync-resolve-{phone}"),
                    caption,
                    !phone,
                    phone && choice.phone.is_none(),
                    p,
                    move |_, cx| {
                        apply(&app, &id, Action::Resolve(choice.clone(), phone));
                        cx.refresh_windows();
                    },
                ));
            }
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(12.))
                    .rounded(px(12.))
                    .bg(argb_to_hsla(p.surface_container))
                    .child(format!("Review changes · {}", review.label))
                    .child(note(p, "On this PC"))
                    .child(review.windows)
                    .child(note(p, "From phone"))
                    .child(review.phone.unwrap_or_else(|| "Delete this entry".into()))
                    .child(actions),
            );
        }

        let panel = &inputs.sync_panel;
        let (facts, page) = {
            let x = read_recover(panel);
            (x.facts, x.page)
        };
        let mut tabs = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.));
        for (kind, label) in [(false, "Chats"), (true, "Saved memories")] {
            let state = panel.clone();
            let count = policy
                .selected
                .values()
                .filter(|s| matches!(s, Selection::Fact(..)) == kind)
                .count();
            tabs = tabs.child(action_pill(
                format!("sync-tab-{kind}"),
                format!("{label} · {count}"),
                kind == facts,
                false,
                p,
                move |_, cx| {
                    *write_recover(&state) = Panel {
                        facts: kind,
                        page: 0,
                    };
                    cx.refresh_windows();
                },
            ));
        }
        card = card.child(tabs);
        if facts && !settings.is_memory_enabled() {
            return card.child(note(p, "Memory is turned off in Agent, Soul & Memory."));
        }
        let mut choices: Vec<_> = if facts {
            ctrl.memory_store
                .get_all_memories()
                .iter()
                .map(|m| (Selection::fact(m), preview(&m.key), preview(&m.content)))
                .collect()
        } else {
            read_recover(&ctrl.saved_conversations)
                .iter()
                .filter_map(|c| {
                    let title = if c.title.is_empty() {
                        "Untitled chat"
                    } else {
                        c.title.as_str()
                    };
                    Some((
                        Selection::chat(c)?,
                        preview(title),
                        if c.messages.len() == 1 {
                            "1 message".into()
                        } else {
                            format!("{} messages", c.messages.len())
                        },
                    ))
                })
                .collect()
        };
        for entry in policy.selected.values() {
            if matches!(entry, Selection::Fact(..)) == facts
                && !choices.iter().any(|(s, _, _)| s == entry)
            {
                choices.push((
                    entry.clone(),
                    "Unavailable item".into(),
                    "Removed or archived · Turn off to forget this selection".into(),
                ));
            }
        }
        let count = choices.len();
        let page = page.min(count.saturating_sub(1) / PAGE);
        if count == 0 {
            return card.child(note(
                p,
                if facts {
                    "No saved memories to share."
                } else {
                    "No saved chats to share."
                },
            ));
        }
        for (i, (item, title, desc)) in choices.into_iter().enumerate().skip(page * PAGE).take(PAGE)
        {
            let selected = policy.selected.values().any(|s| s == &item);
            let app = ctrl.clone();
            let id = device.clone();
            card = card.child(toggle_row(
                format!("sync-item-{facts}-{i}"),
                None,
                title,
                desc,
                selected,
                p,
                move |_, cx| {
                    apply(&app, &id, Action::Select(item.clone(), !selected));
                    cx.refresh_windows();
                },
            ));
        }
        if count > PAGE {
            let mut pager = div().flex().flex_row().items_center().gap(px(8.));
            for (target, label) in [
                (page.checked_sub(1), "Previous"),
                (((page + 1) * PAGE < count).then_some(page + 1), "Next"),
            ] {
                if let Some(target) = target {
                    let state = panel.clone();
                    pager = pager.child(action_pill(
                        format!("sync-page-{target}"),
                        label,
                        false,
                        false,
                        p,
                        move |_, cx| {
                            write_recover(&state).page = target;
                            cx.refresh_windows();
                        },
                    ));
                }
            }
            card =
                card.child(pager.child(format!("Page {} of {}", page + 1, count.div_ceil(PAGE))));
        }
        card.child(note(p,"Turning sync off clears your choices and pending conflicts. Copies already saved on the phone may remain."))
    })
}
