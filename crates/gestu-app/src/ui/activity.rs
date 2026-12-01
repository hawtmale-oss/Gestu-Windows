use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Local, Utc};
use gestu_storage::models::{CommitmentStatus, RunStatus};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};

pub fn render_activity(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    expanded_runs: &HashSet<String>,
    on_toggle_run: impl Fn(String) + Clone + 'static,
) -> impl IntoElement {
    let runs = ctrl.run_ledger.records();
    let commitments = ctrl.commitment_store.list();
    let hb_cfg = ctrl.heartbeat_store.config();
    let hb_logs = ctrl.heartbeat_store.logs();

    let open_commitments = commitments
        .iter()
        .filter(|c| c.status == CommitmentStatus::Open)
        .count();
    let succeeded_runs = runs.iter().filter(|r| r.status == RunStatus::Ok).count();
    let failed_runs = runs
        .iter()
        .filter(|r| matches!(r.status, RunStatus::Failed | RunStatus::Timeout))
        .count();
    let now_ms = Utc::now().timestamp_millis();
    let cutoff_24h = now_ms - 86_400_000;
    let recent_24h: Vec<_> = runs
        .iter()
        .filter(|r| r.ended_at_epoch_ms >= cutoff_24h)
        .collect();
    let recent_24h_ok = recent_24h
        .iter()
        .filter(|r| r.status == RunStatus::Ok)
        .count();
    let recent_24h_err = recent_24h
        .iter()
        .filter(|r| matches!(r.status, RunStatus::Failed | RunStatus::Timeout))
        .count();
    let latest_summary = recent_24h
        .first()
        .map(|r| {
            let head: String = r.summary.chars().take(160).collect();
            format!("{}: {}", r.task_description, head)
        })
        .unwrap_or_else(|| "All quiet in the last 24 hours.".into());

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
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child("Activity & Commitments"),
                )
                // While You Were Away Summary Card
                .child(
                    div()
                        .w_full()
                        .p(px(16.0))
                        .rounded(px(14.0))
                        .border_1()
                        .border_color(argb_alpha(palette.primary, 0.35))
                        .bg(argb_alpha(palette.primary_container, 0.45))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("While You Were Away"),
                                )
                                .child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.primary))
                                        .child(format!(
                                            "Last 24h: {} runs ({} ok, {} failed)",
                                            recent_24h.len(),
                                            recent_24h_ok,
                                            recent_24h_err
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .line_height(px(19.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(latest_summary),
                        ),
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
                            "Successful",
                            &succeeded_runs.to_string(),
                            palette,
                        ))
                        .child(stat_card("Failed", &failed_runs.to_string(), palette)),
                )
                // Heartbeat Log / Status Panel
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
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Heartbeat Status & Log"),
                                )
                                .child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded(px(999.0))
                                        .bg(if hb_cfg.enabled {
                                            argb_alpha(palette.tertiary, 0.16)
                                        } else {
                                            argb_to_hsla(palette.surface_container_high)
                                        })
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if hb_cfg.enabled {
                                            argb_to_hsla(palette.tertiary)
                                        } else {
                                            argb_to_hsla(palette.on_surface_variant)
                                        })
                                        .child(if hb_cfg.enabled {
                                            format!(
                                                "Active · every {}m ({:02}:00–{:02}:00)",
                                                hb_cfg.interval_minutes,
                                                hb_cfg.active_hours_start,
                                                hb_cfg.active_hours_end
                                            )
                                        } else {
                                            "Paused".to_string()
                                        }),
                                ),
                        )
                        .when(hb_cfg.last_heartbeat_epoch_ms > 0, |el| {
                            el.child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(format!(
                                        "Last heartbeat: {}",
                                        format_epoch_ms(hb_cfg.last_heartbeat_epoch_ms)
                                    )),
                            )
                        })
                        .when(hb_logs.is_empty(), |el| {
                            el.child(
                                div()
                                    .py(px(4.0))
                                    .text_size(px(12.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("No heartbeat executions logged yet"),
                            )
                        })
                        .children(hb_logs.into_iter().take(12).map(|entry| {
                            let dot = if entry.success {
                                palette.tertiary
                            } else {
                                palette.error
                            };
                            let detail = entry
                                .error
                                .unwrap_or_else(|| "Heartbeat check completed cleanly".into());
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(line)
                                .bg(argb_to_hsla(palette.surface_container))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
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
                                                .bg(argb_to_hsla(dot)),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(detail),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(format_epoch_ms(entry.timestamp_epoch_ms)),
                                )
                        })),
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
                                .font_weight(FontWeight::SEMIBOLD)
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
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(argb_to_hsla(
                                                        palette.on_primary_container,
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        ctrl_d
                                                            .commitment_store
                                                            .mark_done(&cid_done);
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
                                                        ctrl_c
                                                            .commitment_store
                                                            .cancel(&cid_cancel);
                                                        cx.refresh_windows();
                                                    })
                                                    .child("Cancel"),
                                            ),
                                    )
                                })
                        })),
                )
                // Expandable Run Ledger section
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
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!(
                                    "Background runs ({}) · click a run for details",
                                    runs.len()
                                )),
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
                            let is_expanded = expanded_runs.contains(&r.id);
                            let rid = r.id.clone();
                            let toggle_cb = on_toggle_run.clone();
                            let dur_ms = (r.ended_at_epoch_ms - r.started_at_epoch_ms).max(0);
                            let dot_color = match r.status {
                                RunStatus::Ok => palette.tertiary,
                                RunStatus::Failed | RunStatus::Timeout => palette.error,
                                RunStatus::Cancelled | RunStatus::Skipped => {
                                    palette.on_surface_variant
                                }
                            };
                            let preview_text = if is_expanded || r.summary.chars().count() <= 220 {
                                r.summary.clone()
                            } else {
                                let head: String = r.summary.chars().take(220).collect();
                                format!("{head}...")
                            };
                            div()
                                .id(SharedString::from(format!("run-row-{}", r.id)))
                                .cursor_pointer()
                                .w_full()
                                .min_w_0()
                                .p(px(12.0))
                                .rounded(px(10.0))
                                .border_1()
                                .border_color(if is_expanded {
                                    argb_alpha(palette.primary, 0.45)
                                } else {
                                    line
                                })
                                .bg(argb_to_hsla(palette.surface_container))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .on_click(move |_, _, cx| {
                                    toggle_cb(rid.clone());
                                    cx.refresh_windows();
                                })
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
                                                        .font_weight(FontWeight::MEDIUM)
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
                                                .child(format!(
                                                    "{:?} · {} ms {}",
                                                    r.status,
                                                    dur_ms,
                                                    if is_expanded { "▴" } else { "▾" }
                                                )),
                                        ),
                                )
                                .when(!preview_text.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_size(px(12.5))
                                            .line_height(px(18.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(preview_text),
                                    )
                                })
                                .when(is_expanded, |el| {
                                    let tok_info = format!(
                                        "Started: {} · Ended: {} · Tools: {} · Tokens: {} in / {} out",
                                        format_epoch_ms(r.started_at_epoch_ms),
                                        format_epoch_ms(r.ended_at_epoch_ms),
                                        r.tool_call_count,
                                        r.input_tokens.unwrap_or(0),
                                        r.output_tokens.unwrap_or(0),
                                    );
                                    el.child(
                                        div()
                                            .w_full()
                                            .pt(px(6.0))
                                            .border_t_1()
                                            .border_color(line)
                                            .font_family("JetBrains Mono")
                                            .text_size(px(11.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(tok_info),
                                    )
                                })
                        })),
                ),
        )
}

fn format_epoch_ms(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|dt| {
            let local: DateTime<Local> = dt.into();
            local.format("%Y-%m-%d %H:%M").to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn stat_card(label: &'static str, value: &str, palette: &GestuPalette) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .p(px(14.0))
        .rounded(px(12.0))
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
                .child(label),
        )
        .child(
            div()
                .text_size(px(22.0))
                .font_weight(FontWeight::BOLD)
                .text_color(argb_to_hsla(palette.primary))
                .child(value.to_string()),
        )
}
