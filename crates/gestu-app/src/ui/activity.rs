use std::sync::Arc;

use gestu_storage::models::{CommitmentStatus, RunStatus};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder as _, px,
};

use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};

pub fn render_activity(ctrl: &Arc<AppController>, palette: &GestuPalette) -> impl IntoElement {
    let runs = ctrl.run_ledger.records();
    let commitments = ctrl.commitment_store.list();
    let open_commitments = commitments
        .iter()
        .filter(|c| c.status == CommitmentStatus::Open)
        .count();
    let succeeded_runs = runs.iter().filter(|r| r.status == RunStatus::Ok).count();
    let line = hairline(palette);

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .bg(argb_to_hsla(palette.background))
        .child(
            div()
                .w_full()
                .max_w(px(860.0))
                .mx_auto()
                .p(px(24.0))
                .flex()
                .flex_col()
                .gap(px(20.0))
                .child(
                    div()
                        .text_size(px(22.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child("Activity & Commitments"),
                )
                // Summary Stat Strip
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .child(stat_card(
                            "Open commitments",
                            &open_commitments.to_string(),
                            palette,
                        ))
                        .child(stat_card(
                            "Recorded runs",
                            &runs.len().to_string(),
                            palette,
                        ))
                        .child(stat_card(
                            "Successful runs",
                            &succeeded_runs.to_string(),
                            palette,
                        )),
                )
                // Commitments section
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .p(px(18.0))
                        .rounded(px(14.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container_low))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!("Commitments ({})", commitments.len())),
                        )
                        .when(commitments.is_empty(), |el| {
                            el.child(
                                div()
                                    .py(px(8.0))
                                    .text_size(px(13.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("No commitments recorded yet"),
                            )
                        })
                        .children(commitments.into_iter().take(25).map(|c| {
                            let cid_done = c.id.clone();
                            let cid_cancel = c.id.clone();
                            let ctrl_d = ctrl.clone();
                            let ctrl_c = ctrl.clone();
                            let is_open = c.status == CommitmentStatus::Open;
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .p(px(12.0))
                                .rounded(px(10.0))
                                .border_1()
                                .border_color(line)
                                .bg(argb_to_hsla(palette.surface_container))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .text_size(px(13.5))
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(c.text),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .child(format!("Status: {:?}", c.status)),
                                        ),
                                )
                                .when(is_open, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .flex_row()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "cdone-{}",
                                                        c.id
                                                    )))
                                                    .cursor_pointer()
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(px(8.0))
                                                    .bg(argb_to_hsla(palette.primary_container))
                                                    .text_size(px(12.0))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(argb_to_hsla(
                                                        palette.on_primary_container,
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        ctrl_d.commitment_store.mark_done(&cid_done);
                                                        cx.refresh_windows();
                                                    })
                                                    .child("Done"),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "ccancel-{}",
                                                        c.id
                                                    )))
                                                    .cursor_pointer()
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(px(8.0))
                                                    .bg(argb_to_hsla(
                                                        palette.surface_container_high,
                                                    ))
                                                    .border_1()
                                                    .border_color(line)
                                                    .text_size(px(12.0))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        ctrl_c.commitment_store.cancel(&cid_cancel);
                                                        cx.refresh_windows();
                                                    })
                                                    .child("Cancel"),
                                            ),
                                    )
                                })
                        })),
                )
                // Run Ledger section
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .p(px(18.0))
                        .rounded(px(14.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container_low))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!("Background runs ({})", runs.len())),
                        )
                        .when(runs.is_empty(), |el| {
                            el.child(
                                div()
                                    .py(px(8.0))
                                    .text_size(px(13.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("No scheduled or heartbeat runs have completed yet"),
                            )
                        })
                        .children(runs.into_iter().take(30).map(|r| {
                            let dur_ms = (r.ended_at_epoch_ms - r.started_at_epoch_ms).max(0);
                            let dot_color = match r.status {
                                RunStatus::Ok => palette.tertiary,
                                RunStatus::Failed | RunStatus::Timeout => palette.error,
                                RunStatus::Cancelled | RunStatus::Skipped => {
                                    palette.on_surface_variant
                                }
                            };
                            let summary_text = if r.summary.chars().count() > 260 {
                                let head: String = r.summary.chars().take(260).collect();
                                format!("{head}...")
                            } else {
                                r.summary
                            };
                            div()
                                .w_full()
                                .min_w_0()
                                .p(px(12.0))
                                .rounded(px(10.0))
                                .border_1()
                                .border_color(line)
                                .bg(argb_to_hsla(palette.surface_container))
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .w(px(7.0))
                                                        .h(px(7.0))
                                                        .flex_shrink_0()
                                                        .rounded(px(999.0))
                                                        .bg(argb_to_hsla(dot_color)),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(13.5))
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(argb_to_hsla(
                                                            palette.on_background,
                                                        ))
                                                        .child(format!(
                                                            "{:?} · {}",
                                                            r.kind, r.task_description
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(11.5))
                                                .font_family("JetBrains Mono")
                                                .text_color(argb_alpha(
                                                    palette.on_surface_variant,
                                                    0.85,
                                                ))
                                                .child(format!("{:?} · {} ms", r.status, dur_ms)),
                                        ),
                                )
                                .when(!summary_text.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .pl(px(15.0))
                                            .text_size(px(12.5))
                                            .line_height(px(19.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(summary_text),
                                    )
                                })
                        })),
                ),
        )
}

fn stat_card(label: &str, value: &str, palette: &GestuPalette) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .p(px(16.0))
        .rounded(px(14.0))
        .border_1()
        .border_color(hairline(palette))
        .bg(argb_to_hsla(palette.surface_container_low))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(22.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(value.to_string()),
        )
}
