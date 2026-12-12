//! Foreground controls for a single explicitly paired project.
use super::{
    SettingsInputs,
    components::{action_pill, card_header, field_label, settings_card_with, themed_input_box},
};
use crate::{
    icons::IconName,
    project_memory::{self as memory, Choice, Peer, Snapshot},
    state::{AppController, UiNotification},
    theme::{GestuPalette, argb_to_hsla, hairline},
    turn_runtime::{read_recover, write_recover},
};
use gestu_storage::models::MemoryEntry;
use gpui_kit::{Div, ParentElement, Styled, component::input::Input, div, px};
use std::{
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::mpsc;

#[derive(Default)]
pub(super) struct Panel {
    session: Option<mpsc::Sender<Option<Choice>>>,
    project: Option<Snapshot>,
    review: Option<Choice>,
    picker: bool,
    busy: bool,
    message: &'static str,
}

type Handle = Arc<RwLock<Panel>>;

// Each connection owns a channel. Closing it invalidates all late results
// including a response from a different project with the same display name.
fn connect(ctrl: &Arc<AppController>, state: &Handle, code: String) {
    let (tx, mut rx) = mpsc::channel(1);
    let session = tx.downgrade();
    {
        let mut pane = write_recover(state);
        if pane.session.is_some() {
            return;
        }
        *pane = Panel {
            session: Some(tx),
            busy: true,
            ..Default::default()
        };
    }
    let weak = Arc::downgrade(state);
    let (settings, store, ui) = (
        ctrl.settings.clone(),
        ctrl.memory_store.clone(),
        ctrl.ui_tx.clone(),
    );
    ctrl.runtime.spawn(async move {
        let show = |current: Option<&Snapshot>, message| {
            if let Some(state) = weak.upgrade() {
                let mut pane = write_recover(&state);
                if session.upgrade().is_none() {
                    return;
                }
                if let Some(project) = current {
                    if pane.project.as_ref() != Some(project) {
                        pane.review = None;
                        pane.project = Some(project.clone());
                    }
                    pane.busy = false;
                    pane.message = message;
                } else {
                    *pane = Panel {
                        message,
                        ..Default::default()
                    };
                }
                let _ = ui.send(UiNotification::Refresh);
            }
        };
        let connected = Peer::connect(&code, settings.clone()).await;
        drop(code);
        if rx.is_closed() {
            return;
        }
        let mut peer = match connected {
            Ok(peer) => peer,
            Err(e) => {
                show(None, e);
                return;
            }
        };
        show(
            Some(&peer.current),
            "Connected. Published facts update automatically.",
        );
        loop {
            if !memory::allowed(&settings) {
                show(None, memory::DISABLED);
                return;
            }
            let action = tokio::select! {
                biased;
                cmd=rx.recv()=>match cmd{Some(cmd)=>cmd,None=>return},
                signal=peer.events.recv()=>{
                    if signal.is_none(){show(None,"Updates stopped. Reconnect to continue.");return}
                    let Some(state)=weak.upgrade() else{return};
                    let mut pane=write_recover(&state);
                    if session.upgrade().is_none(){return}
                    if pane.busy {continue}
                    pane.busy=true;
                    None
                },
                _=tokio::time::sleep(Duration::from_secs(1))=>continue,
            };
            let before = peer.current.facts.clone();
            let result = peer.refresh().await;
            if rx.is_closed() {
                return;
            }
            if let Err(e) = result {
                show(None, e);
                return;
            }
            let message = if let Some(choice) = action {
                if before != peer.current.facts {
                    "The project changed. Review the latest versions."
                } else {
                    peer.apply(&store, &choice).await.unwrap_or_else(|e| e)
                }
            } else if before != peer.current.facts {
                "Project updated. Your Windows memories are unchanged."
            } else {
                "Up to date."
            };
            if rx.is_closed() {
                return;
            }
            show(Some(&peer.current), message);
        }
    });
}

fn submit(state: &Handle, confirm: bool) {
    let mut pane = write_recover(state);
    if pane.busy {
        return;
    }
    let choice = if confirm {
        let Some(choice) = pane.review.take() else {
            return;
        };
        Some(choice)
    } else {
        None
    };
    if pane
        .session
        .as_ref()
        .is_some_and(|tx| tx.try_send(choice).is_ok())
    {
        pane.busy = true;
        pane.picker = false;
    }
}

fn row() -> Div {
    div().w_full().flex().flex_row().flex_wrap().gap(px(8.))
}
fn block(p: &GestuPalette) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .pt(px(10.))
        .border_t_1()
        .border_color(hairline(p))
}
fn body(s: impl Into<String>, p: &GestuPalette) -> Div {
    div()
        .w_full()
        .text_size(px(14.))
        .text_color(argb_to_hsla(p.on_background))
        .child(s.into())
}
fn review_button(
    id: String,
    label: &'static str,
    state: &Handle,
    choice: Choice,
    p: &GestuPalette,
) -> Div {
    let state = state.clone();
    row().child(action_pill(id, label, false, false, p, move |_, cx| {
        let mut pane = write_recover(&state);
        pane.review = Some(choice.clone());
        pane.picker = false;
        cx.refresh_windows();
    }))
}

pub(super) fn render(
    ctrl: &Arc<AppController>,
    p: &GestuPalette,
    inputs: &SettingsInputs,
    local: &[MemoryEntry],
) -> Div {
    let state = &inputs.project_panel;
    let pane = read_recover(state);
    let enabled = memory::allowed(&ctrl.settings);
    let highlighted = inputs.is_highlighted(super::search::card_ids::AGENT_PROJECT_MEMORY);
    settings_card_with(p, highlighted, |card| {
        let mut card = card.child(card_header(
            IconName::Brain,
            "Project memory",
            Some(if cfg!(feature = "project-lab") {
                "Desktop Lab · Uses a separate Windows profile"
            } else {
                "Review published facts from the local Project Manager"
            }),
            p,
        ));
        if !enabled {
            card = card.child(field_label(memory::DISABLED, p))
        }
        if !pane.message.is_empty() && enabled {
            card = card.child(field_label(pane.message, p))
        }
        if pane.busy {
            return card.child(field_label("Checking the local project…", p));
        }
        let Some(project) = pane.project.as_ref().filter(|_| enabled) else {
            if enabled {
                let c = ctrl.clone();
                let field = inputs.project_link.clone();
                let state = state.clone();
                card=card.child(body("In Project Manager, open Devices and create a Windows code. While connected, published facts update here. Only your last project view is cached in encrypted settings. The code expires when the host stops.",p))
                    .child(themed_input_box(p,Input::new(&inputs.project_link)))
                    .child(row().child(action_pill("project-connect","Connect and cache",true,false,p,move|window,cx|{
                        let code=field.read(cx).value().to_string();
                        field.update(cx,|s,c|s.set_value("",window,c));
                        connect(&c,&state,code);
                        cx.refresh_windows();
                    })));
            }
            if pane.session.is_none()
                && ctrl
                    .settings
                    .get_string(memory::CACHE)
                    .is_some_and(|s| !s.is_empty())
            {
                let settings = ctrl.settings.clone();
                let state = state.clone();
                card = card.child(row().child(action_pill(
                    "project-clear",
                    "Clear cached project",
                    false,
                    true,
                    p,
                    move |_, cx| {
                        let old = settings.get_string(memory::CACHE);
                        let mut pane = write_recover(&state);
                        if pane.session.is_none() {
                            pane.message = if settings.raw().compare_and_set_string(
                                memory::CACHE,
                                old.as_deref(),
                                "",
                            ) {
                                "Cleared the cached project. Saved Windows memories are unchanged."
                            } else {
                                "Could not clear the project cache."
                            };
                        }
                        cx.refresh_windows();
                    },
                )));
            }
            return card;
        };
        let (refresh, disconnect, pick) = (state.clone(), state.clone(), state.clone());
        card = card
            .child(body(
                format!(
                    "{}  ·  {}  ·  {} published",
                    project.name,
                    &project.project_id[..8],
                    project.facts.len()
                ),
                p,
            ))
            .child(
                row()
                    .child(action_pill(
                        "project-refresh",
                        "Refresh",
                        false,
                        false,
                        p,
                        move |_, cx| {
                            submit(&refresh, false);
                            cx.refresh_windows();
                        },
                    ))
                    .child(action_pill(
                        "project-pick",
                        if pane.picker {
                            "Close list"
                        } else {
                            "Offer a Windows fact"
                        },
                        false,
                        false,
                        p,
                        move |_, cx| {
                            let mut pane = write_recover(&pick);
                            pane.review = None;
                            pane.picker = !pane.picker;
                            cx.refresh_windows();
                        },
                    ))
                    .child(action_pill(
                        "project-close",
                        "Disconnect",
                        false,
                        false,
                        p,
                        move |_, cx| {
                            *write_recover(&disconnect) = Panel::default();
                            cx.refresh_windows();
                        },
                    )),
            );
        if let Some(choice) = &pane.review {
            let (mut item,confirm)=match choice {
                Choice::Keep(fact,old)=>{
                    let mut item=block(p).child(field_label(&format!("{}  ·  {}  ·  {:?}",fact.device,fact.key,fact.category),p))
                        .child(body(fact.text.clone(),p));
                    if let Some(old)=old{
                        item=item.child(field_label(&format!("Replaces this Windows memory  ·  {:?}",old.category),p))
                            .child(body(old.content.clone(),p));
                    } else {
                        item=item.child(field_label("This adds one long-term memory on Windows.",p));
                    }
                    (item,if old.is_some(){"Replace on Windows"}else{"Save on Windows"})
                }
                Choice::Offer(entry)=>(block(p).child(field_label(&format!("Windows  ·  {}  ·  {:?}",entry.key,entry.category),p))
                    .child(body(entry.content.clone(),p))
                    .child(field_label("Send this fact to the project inbox for review. Publishing is a separate step.",p)),"Send for review")
            };
            let (approve, cancel) = (state.clone(), state.clone());
            item = item.child(
                row()
                    .child(action_pill(
                        "project-confirm",
                        confirm,
                        true,
                        false,
                        p,
                        move |_, cx| {
                            submit(&approve, true);
                            cx.refresh_windows()
                        },
                    ))
                    .child(action_pill(
                        "project-cancel",
                        "Cancel",
                        false,
                        false,
                        p,
                        move |_, cx| {
                            write_recover(&cancel).review = None;
                            cx.refresh_windows();
                        },
                    )),
            );
            return card.child(item);
        }
        if pane.picker {
            let mut any = false;
            for (i, entry) in local
                .iter()
                .enumerate()
                .filter(|(_, e)| memory::eligible(e) && !project.facts.iter().any(|f| f.matches(e)))
            {
                any = true;
                card = card.child(
                    block(p)
                        .child(field_label(&entry.key, p))
                        .child(body(entry.content.clone(), p))
                        .child(review_button(
                            format!("project-local-{i}"),
                            "Review offer",
                            state,
                            Choice::Offer(entry.clone()),
                            p,
                        )),
                );
            }
            if !any {
                card = card.child(field_label("No other eligible Windows memories.", p))
            }
            return card;
        }
        for (i, fact) in project.facts.iter().enumerate() {
            let old = local.iter().find(|e| e.key == fact.key);
            let mut item = block(p)
                .child(field_label(
                    &format!("{}  ·  {}  ·  {:?}", fact.device, fact.key, fact.category),
                    p,
                ))
                .child(body(fact.text.clone(), p));
            if old.is_some_and(|e| fact.matches(e)) {
                item = item.child(field_label("Saved on Windows", p));
            } else {
                item = item.child(review_button(
                    format!("project-shared-{i}"),
                    if old.is_some() {
                        "Compare versions"
                    } else {
                        "Review and save"
                    },
                    state,
                    Choice::Keep(fact.clone(), old.cloned()),
                    p,
                ));
            }
            card = card.child(item);
        }
        card
    })
}
