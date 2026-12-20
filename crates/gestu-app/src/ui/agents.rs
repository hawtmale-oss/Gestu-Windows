//! Session-scoped worker progress. The visibility preference survives a restart.
use super::composer::icon_button;
use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::turn_runtime::read_recover;
use gestu_tools::subagent::SubagentManager;
use gpui_kit::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub(super) const KEY: &str = "chat_subagent_panel";
pub const WIDTH: f32 = 304.;
pub fn enabled(ctrl: &AppController) -> bool {
    ctrl.settings.raw().get_bool(KEY).unwrap_or(false)
}
pub fn show(ctrl: &AppController, open: bool) {
    ctrl.set_composer_menu(None);
    ctrl.settings.raw().put_bool(super::work::KEY, false);
    if open {
        if super::workspace::panel(*read_recover(&ctrl.active_route)) {
            super::workspace::open(ctrl, crate::state::AppRoute::Chat);
        }
        ctrl.today_drawer_open.store(false, Ordering::SeqCst);
        ctrl.side_chat_set_open(false);
    }
    ctrl.settings.raw().put_bool(KEY, open);
}
pub fn visible(ctrl: &AppController, width: f32) -> bool {
    (enabled(ctrl) || super::work::enabled(ctrl))
        && !(width >= 1180. && ctrl.today_drawer_open.load(Ordering::SeqCst))
        && !(width >= 960. && ctrl.side_chat_is_open())
}
pub fn docked(width: f32) -> bool {
    width >= 1020.
}

pub fn toggle_button(
    ctrl: &Arc<AppController>,
    p: &GestuPalette,
    label: bool,
    open: bool,
) -> AnyElement {
    let c = ctrl.clone();
    div()
        .id("toggle-subagents")
        .cursor_pointer()
        .flex_shrink_0()
        .flex()
        .items_center()
        .h(px(32.))
        .px(px(9.))
        .gap(px(5.))
        .rounded(px(16.))
        .border_1()
        .border_color(hairline(p))
        .text_size(px(12.))
        .text_color(argb_to_hsla(p.on_background))
        .when(open, |b| b.bg(argb_to_hsla(p.secondary_container)))
        .hover(|s| s.bg(argb_to_hsla(p.surface_container_high)))
        .on_click(move |_, _, cx| {
            show(&c, !open);
            cx.refresh_windows()
        })
        .child(icon(IconName::Bot, px(16.), argb_to_hsla(p.primary)))
        .when(label, |b| b.child("Agents"))
        .into_any_element()
}

pub fn panel(ctrl: &Arc<AppController>, p: &GestuPalette, width: f32) -> AnyElement {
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
    let mut list = div()
        .id(SharedString::from(format!("worker-list-{cid}")))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(12.));
    if rows.is_empty() {
        list=list.child(div().pt(px(10.)).text_size(px(13.)).text_color(argb_to_hsla(p.on_surface_variant))
            .child("No subagents in this chat yet. Ask Gestu to delegate a task. Results from this session will appear here."));
    }
    for row in rows {
        let id = row["agent_id"].as_str().unwrap_or_default().to_owned();
        let state = row["status"].as_str().unwrap_or_default();
        let live = state == "running";
        let detail = if live {
            row["active_tool"]
                .as_str()
                .or(row["last_activity"].as_str())
                .unwrap_or("Working…")
        } else {
            row["error"]
                .as_str()
                .or(row["summary"].as_str())
                .unwrap_or("No result returned.")
        };
        let stop = ctrl.clone();
        let color = match state {
            "failed" => p.error,
            "running" => p.primary,
            _ => p.on_surface_variant,
        };
        let ms = row["elapsed_ms"].as_u64().unwrap_or(0);
        let n = row["tool_calls"].as_u64().unwrap_or(0);
        let meta = format!(
            "{} · {:.1}s · {} tool call{}",
            state,
            ms as f64 / 1000.,
            n,
            if n == 1 { "" } else { "s" }
        );
        list = list.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(12.))
                .bg(argb_to_hsla(p.surface_container))
                .rounded(px(12.))
                .border_1()
                .border_color(hairline(p))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(row["role"].as_str().unwrap_or("Worker").to_owned()),
                        )
                        .when(live, |e| {
                            e.child(
                                div()
                                    .id(SharedString::from(format!("stop-worker-{id}")))
                                    .cursor_pointer()
                                    .text_color(argb_to_hsla(p.error))
                                    .on_click(move |_, _, cx| {
                                        let _ = SubagentManager::global().kill(
                                            &id,
                                            false,
                                            &stop.data_dir,
                                        );
                                        cx.refresh_windows();
                                    })
                                    .child("Stop"),
                            )
                        }),
                )
                .child(
                    div()
                        .text_color(argb_to_hsla(color))
                        .text_size(px(11.5))
                        .child(meta),
                )
                .child(div().w_full().text_size(px(13.)).child(detail.to_owned())),
        );
    }
    div()
        .id("subagents-panel")
        .occlude()
        .h_full()
        .flex_shrink_0()
        .w(px(WIDTH.min(width - 20.)))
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
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .h(px(52.))
                .px(px(12.))
                .gap(px(8.))
                .child(icon(IconName::Bot, px(17.), argb_to_hsla(p.primary)))
                .child(
                    div()
                        .flex_1()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Agents"),
                )
                .when(running > 0, |el| el.child(format!("{running} running")))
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
        .child(div().p(px(12.)).flex().flex_col().gap(px(7.)).flex_shrink_0()
            .border_b_1().border_color(hairline(p))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Main Chat coordinates"))
            .child(if !available { "Enable agent tools in Settings to delegate work." }
                else if automatic { "Chat can split complex requests across agents. Each agent uses additional inference." }
                else { "Ask Chat to delegate work, or allow it to decide for this conversation." })
            .when(available, |el| el.child(
                div().id("agent-mode").cursor_pointer().rounded(px(8.)).p(px(8.))
                    .bg(argb_to_hsla(if automatic {p.secondary_container} else {p.surface_container_high}))
                    .on_click(move |_,_,cx| {
                        rt.coordinate_agents.store(!automatic, Ordering::Relaxed);
                        cx.refresh_windows();
                    })
                    .child(if automatic { "Automatic delegation  ·  On" } else { "Automatic delegation  ·  Off" })
            ))
            .when(available && has_workers, |el| el.child(
                div().id("collect-agents").cursor_pointer().text_color(argb_to_hsla(p.primary))
                    .on_click(move |_,_,cx| {
                        if *read_recover(&gather.current_conversation_id) == cid {
                            gather.send_user_message("Collect the latest results from this chat’s agents. Summarize the outcome, changed files and outstanding work here. Do not start new agents.".into());
                        }
                        cx.refresh_windows();
                    }).child("Summarize results in Chat")
            )))
        .child(list)
        .into_any_element()
}
