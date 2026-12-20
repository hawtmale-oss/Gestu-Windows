use crate::turn_runtime::lock_recover;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Local, Utc};
use gestu_storage::models::{CommitmentStatus, RunKind, RunStatus, TrustLedgerEntry};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use uuid::Uuid;

use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuRadius, GestuSemantics, GestuSpacing, card_plate, page_header, row_icon_tile,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivityFilter {
    All,
    Scheduled,
    Heartbeat,
    Failed,
}

impl ActivityFilter {
    const ALL: &'static [Self] = &[Self::All, Self::Scheduled, Self::Heartbeat, Self::Failed];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Scheduled => "Scheduled",
            Self::Heartbeat => "Heartbeat",
            Self::Failed => "Failed",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::All => IconName::Layers,
            Self::Scheduled => IconName::CalendarCheck,
            Self::Heartbeat => IconName::Activity,
            Self::Failed => IconName::TriangleAlert,
        }
    }
}

// Historical records predate structured error kinds. Keep the original detail
// available, and never infer a driver reset from a disconnected model server.
fn incident(summary: &str, kind: Option<&str>, status: RunStatus) -> (&'static str, &'static str) {
    let text = summary.to_ascii_lowercase();
    if kind == Some("interrupted") {
        (
            "Interrupted",
            "Check for partial changes before starting over.",
        )
    } else if kind == Some("no_service") {
        (
            "No eligible model",
            "Review the selected model and privacy settings.",
        )
    } else if text.contains("cuda") || text.contains("gpu driver") {
        (
            "Local engine interruption",
            "Check Local AI logs. Safe Mode alone cannot identify the cause.",
        )
    } else if text.contains("context") && (text.contains("exceed") || text.contains("too long")) {
        (
            "Context limit",
            "Shorten the input or choose a model with more context.",
        )
    } else if text.contains("402") && (text.contains("credit") || text.contains("billing")) {
        (
            "Provider credit",
            "Check the provider balance or select another service.",
        )
    } else if text.contains("llama") && text.contains("server") {
        (
            "Local server error",
            "Check model readiness and the Local AI log.",
        )
    } else if status == RunStatus::Timeout || text.contains("timed out") {
        ("Timed out", "Check whether any actions completed.")
    } else if text.contains("connection") || text.contains("offline") {
        (
            "Connection issue",
            "Check the service connection before retrying.",
        )
    } else {
        ("Run failed", "Review the error and action history.")
    }
}

static ACTIVITY_FILTER: Mutex<ActivityFilter> = Mutex::new(ActivityFilter::All);
static REVERTED_RECEIPTS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn current_filter() -> ActivityFilter {
    *lock_recover(&ACTIVITY_FILTER)
}

fn set_filter(filter: ActivityFilter) {
    *lock_recover(&ACTIVITY_FILTER) = filter;
}

fn is_receipt_reverted(id: &str) -> bool {
    lock_recover(&REVERTED_RECEIPTS)
        .as_ref()
        .is_some_and(|s| s.contains(id))
}

fn mark_receipt_reverted(id: String) {
    let mut guard = lock_recover(&REVERTED_RECEIPTS);
    guard.get_or_insert_with(HashSet::new).insert(id);
}

/// S9b: human-readable one-liner for a stored run summary. Provider
/// failures arrive as `Provider error: HTTP 402: {json}` blobs — show
/// the provider's `message` in plain words; the raw text stays
/// available in the expanded row. Fallback: first line, collapsed.
pub fn plain_summary(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find('{') {
        if let Some(value) = serde_json::Deserializer::from_str(&trimmed[start..])
            .into_iter::<serde_json::Value>()
            .next()
            .map(|r| r.ok())
            .flatten()
        {
            let msg = value
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .or_else(|| value.get("message").and_then(|m| m.as_str()))
                .or_else(|| value.get("error").and_then(|e| e.as_str()));
            if let Some(m) = msg {
                let collapsed = m.split_whitespace().collect::<Vec<_>>().join(" ");
                if !collapsed.is_empty() {
                    return collapsed;
                }
            }
        }
    }
    let first_line = trimmed.lines().next().unwrap_or("").trim();
    first_line.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn render_activity(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    expanded_runs: &HashSet<String>,
    on_toggle_run: impl Fn(String) + Clone + 'static,
) -> impl IntoElement {
    let filter = current_filter();
    let runs = ctrl.run_ledger.records();
    let tasks = ctrl.task_store.list_tasks();
    let now = Utc::now().timestamp_millis();
    let overdue = tasks
        .iter()
        .filter(|t| {
            t.status == gestu_storage::models::TaskStatus::Pending
                && t.trigger != gestu_storage::models::TaskTrigger::Heartbeat
                && !t.is_hidden
                && t.scheduled_at_epoch_ms > 0
                && t.scheduled_at_epoch_ms < now - 60_000
                && t.running_since_epoch_ms == 0
        })
        .count();
    let mut incidents = std::collections::BTreeMap::new();
    for r in runs
        .iter()
        .filter(|r| matches!(r.status, RunStatus::Failed | RunStatus::Timeout))
    {
        let (category, _) = incident(&r.summary, r.error_kind.as_deref(), r.status);
        *incidents.entry(category).or_insert(0usize) += 1;
    }
    let commitments = ctrl.commitment_store.list();
    let trust_entries = ctrl.trust_ledger.entries();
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
    let scheduled_count = runs.iter().filter(|r| r.kind == RunKind::Scheduled).count();
    let heartbeat_count = runs.iter().filter(|r| r.kind == RunKind::Heartbeat).count();

    let filtered_runs: Vec<_> = runs
        .iter()
        .filter(|r| match filter {
            ActivityFilter::All => true,
            ActivityFilter::Scheduled => r.kind == RunKind::Scheduled,
            ActivityFilter::Heartbeat => r.kind == RunKind::Heartbeat,
            ActivityFilter::Failed => matches!(r.status, RunStatus::Failed | RunStatus::Timeout),
        })
        .cloned()
        .collect();

    let filtered_hb_logs: Vec<_> = match filter {
        ActivityFilter::Failed => hb_logs.into_iter().filter(|e| !e.success).collect(),
        _ => hb_logs,
    };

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
            let head: String = plain_summary(&r.summary).chars().take(200).collect();
            format!("{}: {}", r.task_description, head)
        })
        .unwrap_or_else(|| "All quiet in the last 24 hours.".into());

    let line = hairline(palette);
    let sem = GestuSemantics::for_palette(palette);
    let show_heartbeat_panel = matches!(
        filter,
        ActivityFilter::All | ActivityFilter::Heartbeat | ActivityFilter::Failed
    );

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .bg(argb_to_hsla(palette.background))
        .child(
            // Outer full-width flex centering wrapper so max-w 960px centers reliably in GPUI
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .px(px(if ctrl.current_geometry().width < 520. { 8. } else { GestuSpacing::XXL }))
                .py(px(GestuSpacing::XXL))
                .child(
                    div()
                        .w_full()
                        .max_w(px(960.0))
                        .flex()
                        .flex_col()
                        .gap(px(GestuSpacing::XL))
                        .child(page_header(
                            "Activity & Commitments",
                            "Background runs, heartbeat checks, open commitments & world action receipts",
                            palette,
                        ))
                        .when(overdue > 0, |el| el.child(div().text_color(argb_to_hsla(palette.error))
                            .child(format!("{overdue} overdue • Review upcoming jobs in Today"))))
                        .when(!incidents.is_empty(), |el| {
                            let counts = incidents.iter().map(|(category, n)| format!("{category} ×{n}"))
                                .collect::<Vec<_>>().join("   ·   ");
                            el.child(div().text_size(px(13.)).line_height(px(19.))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!("Recorded failures   {counts}")))
                        })
                        // Filter Chips Row
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(GestuSpacing::SM))
                                .children(ActivityFilter::ALL.iter().copied().map(|f| {
                                    let active = f == filter;
                                    let count = match f {
                                        ActivityFilter::All => runs.len(),
                                        ActivityFilter::Scheduled => scheduled_count,
                                        ActivityFilter::Heartbeat => heartbeat_count,
                                        ActivityFilter::Failed => failed_runs,
                                    };
                                    div()
                                        .id(SharedString::from(format!("activity-filter-{f:?}")))
                                        .cursor_pointer()
                                        .h(px(34.0))
                                        .px(px(12.0))
                                        .rounded(px(GestuRadius::PILL))
                                        .border_1()
                                        .border_color(if active {
                                            argb_alpha(palette.secondary, 0.55)
                                        } else {
                                            argb_to_hsla(palette.outline_variant)
                                        })
                                        .bg(if active {
                                            argb_to_hsla(palette.secondary_container)
                                        } else {
                                            argb_to_hsla(palette.surface_container)
                                        })
                                        .hover(|s| {
                                            s.bg(argb_to_hsla(palette.surface_container_high))
                                        })
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .on_click(move |_, _, cx| {
                                            set_filter(f);
                                            cx.refresh_windows();
                                        })
                                        .child(icon(
                                            f.icon(),
                                            px(13.5),
                                            argb_to_hsla(if active {
                                                palette.on_secondary_container
                                            } else if f == ActivityFilter::Failed && failed_runs > 0
                                            {
                                                palette.error
                                            } else {
                                                palette.on_surface_variant
                                            }),
                                        ))
                                        .child(
                                            div()
                                                .whitespace_nowrap()
                                                .text_size(px(12.5))
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(argb_to_hsla(if active {
                                                    palette.on_secondary_container
                                                } else {
                                                    palette.on_background
                                                }))
                                                .child(f.label()),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(if active {
                                                    argb_alpha(palette.secondary, 0.22)
                                                } else {
                                                    argb_to_hsla(palette.surface_container_high)
                                                })
                                                .font_family("JetBrains Mono")
                                                .text_size(px(10.5))
                                                .text_color(argb_to_hsla(if active {
                                                    palette.on_secondary_container
                                                } else {
                                                    palette.on_surface_variant
                                                }))
                                                .child(count.to_string()),
                                        )
                                })),
                        )
                        // While You Were Away Summary Card
                        .child(
                            div()
                                .w_full()
                                .p(px(GestuSpacing::LG))
                                .rounded(px(GestuRadius::CARD))
                                .border_1()
                                .border_color(argb_alpha(palette.primary, 0.35))
                                .bg(argb_alpha(palette.primary, if palette.dark { 0.08 } else { 0.06 }))
                                .flex()
                                .flex_row()
                                .items_start()
                                .gap(px(GestuSpacing::MD))
                                .child(row_icon_tile(palette, IconName::Sparkles))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .text_size(px(14.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(argb_to_hsla(
                                                            palette.on_background,
                                                        ))
                                                        .child("While You Were Away"),
                                                )
                                                .child(
                                                    div()
                                                        .font_family("JetBrains Mono")
                                                        .text_size(px(11.0))
                                                        .text_color(argb_to_hsla(palette.primary))
                                                        .child(format!(
                                                            "Last 24h: {} runs · {} ok · {} failed",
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
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .child(latest_summary),
                                        ),
                                ),
                        )
                        // Summary Stat Strip
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .gap(px(GestuSpacing::MD))
                                .child(stat_card(
                                    "Open commitments",
                                    &open_commitments.to_string(),
                                    IconName::ListChecks,
                                    palette.primary,
                                    palette,
                                ))
                                .child(stat_card(
                                    "Recorded runs",
                                    &runs.len().to_string(),
                                    IconName::Activity,
                                    palette.secondary,
                                    palette,
                                ))
                                .child(stat_card(
                                    "Successful",
                                    &succeeded_runs.to_string(),
                                    IconName::CircleCheck,
                                    sem.status_ok,
                                    palette,
                                ))
                                .child(stat_card(
                                    "Failed",
                                    &failed_runs.to_string(),
                                    IconName::TriangleAlert,
                                    if failed_runs > 0 {
                                        palette.error
                                    } else {
                                        palette.on_surface_variant
                                    },
                                    palette,
                                )),
                        )
                        // Expandable Run Ledger section
                        .child(
                            card_plate(palette)
                                .w_full()
                                .min_w_0()
                                .p(px(GestuSpacing::XL))
                                .flex()
                                .flex_col()
                                .gap(px(GestuSpacing::MD))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(GestuSpacing::MD))
                                                .child(row_icon_tile(palette, IconName::Clock))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .gap(px(2.0))
                                                        .child(
                                                            div()
                                                                .text_size(px(15.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(argb_to_hsla(
                                                                    palette.on_background,
                                                                ))
                                                                .child(format!(
                                                                    "Background runs ({})",
                                                                    filtered_runs.len()
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.0))
                                                                .text_color(argb_to_hsla(
                                                                    palette.on_surface_variant,
                                                                ))
                                                                .child(
                                                                    "Click any run to inspect tokens, tools, and timing",
                                                                ),
                                                        ),
                                                ),
                                        ),
                                )
                                .when(filtered_runs.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .py(px(8.0))
                                            .text_size(px(13.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(match filter {
                                                ActivityFilter::All => {
                                                    "No scheduled or heartbeat runs have completed yet."
                                                }
                                                ActivityFilter::Scheduled => {
                                                    "No scheduled task runs recorded yet."
                                                }
                                                ActivityFilter::Heartbeat => {
                                                    "No heartbeat runs recorded yet."
                                                }
                                                ActivityFilter::Failed => {
                                                    "No failed or timed-out runs — everything looks healthy."
                                                }
                                            }),
                                    )
                                })
                                .children(filtered_runs.into_iter().take(30).map(|r| {
                                    let is_expanded = expanded_runs.contains(&r.id);
                                    let review = tasks.iter().find(|t| is_expanded
                                        && r.status == RunStatus::Failed && r.task_id.as_ref() == Some(&t.id)
                                        && t.trigger == gestu_storage::models::TaskTrigger::Time
                                        && t.status == gestu_storage::models::TaskStatus::Completed
                                        && !t.is_hidden && t.running_since_epoch_ms == 0
                                        && t.recent_executions.first().is_some_and(|e| !e.success && e.timestamp_epoch_ms == r.ended_at_epoch_ms)).cloned();
                                    let rid = r.id.clone();
                                    let toggle_cb = on_toggle_run.clone();
                                    let dur_ms = (r.ended_at_epoch_ms - r.started_at_epoch_ms).max(0);
                                    let dot_color = match r.status {
                                        RunStatus::Ok => sem.status_ok,
                                        RunStatus::Failed | RunStatus::Timeout => palette.error,
                                        RunStatus::Cancelled | RunStatus::Skipped => {
                                            palette.on_surface_variant
                                        }
                                    };
                                    let preview_text = if is_expanded {
                                        r.summary.clone()
                                    } else {
                                        let plain = plain_summary(&r.summary);
                                        if plain.chars().count() <= 220 {
                                            plain
                                        } else {
                                            let head: String =
                                                plain.chars().take(220).collect();
                                            format!("{head}…")
                                        }
                                    };
                                    div()
                                        .id(SharedString::from(format!("run-row-{}", r.id)))
                                        .cursor_pointer()
                                        .w_full()
                                        .min_w_0()
                                        .p(px(12.0))
                                        .rounded(px(GestuRadius::CHIP))
                                        .border_1()
                                        .border_color(if is_expanded {
                                            argb_alpha(palette.secondary, 0.50)
                                        } else {
                                            line
                                        })
                                        .bg(argb_to_hsla(palette.surface_container))
                                        .hover(|s| {
                                            s.bg(argb_to_hsla(palette.surface_container_high))
                                        })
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
                                                                .rounded(px(GestuRadius::PILL))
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
                                                        .flex()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            div()
                                                                .font_family("JetBrains Mono")
                                                                .text_size(px(11.5))
                                                                .text_color(argb_alpha(
                                                                    palette.on_surface_variant,
                                                                    0.85,
                                                                ))
                                                                .child(format!(
                                                                    "{:?} · {}",
                                                                    r.status,
                                                                    format_duration_ms(dur_ms)
                                                                )),
                                                        )
                                                        .child(icon(
                                                            if is_expanded {
                                                                IconName::ChevronUp
                                                            } else {
                                                                IconName::ChevronDown
                                                            },
                                                            px(13.0),
                                                            argb_to_hsla(
                                                                palette.on_surface_variant,
                                                            ),
                                                        )),
                                                ),
                                        )
                                        .when(is_expanded && matches!(r.status, RunStatus::Failed | RunStatus::Timeout), |el| {
                                            let (category, hint) = incident(&r.summary, r.error_kind.as_deref(), r.status);
                                            el.child(div().text_size(px(13.)).text_color(argb_to_hsla(palette.on_background))
                                                .child(format!("{category} · {hint}")))
                                        })
                                        .when_some(review, |el, task| {
                                            let controller = ctrl.clone();
                                            el.child(div().text_size(px(13.)).child(format!("Review current instructions before restarting. Prior actions may already have run. {}", task.prompt)))
                                                .child(div().id(SharedString::from(format!("retry-{}", r.id)))
                                                .text_color(argb_to_hsla(palette.primary)).py(px(8.)).cursor_pointer()
                                                .child(if ctrl.settings.is_scheduling_enabled() { "Retry once from the beginning" } else { "Queue one retry for when scheduling resumes" })
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    controller.task_store.retry_reviewed(&task, Utc::now().timestamp_millis());
                                                    cx.refresh_windows();
                                                }))
                                        })
                                        .when(!preview_text.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .text_size(px(12.5))
                                                    .line_height(px(18.0))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(preview_text),
                                            )
                                        })
                                        .when(is_expanded, |el| {
                                            let tok_info = format!(
                                                "Started: {} · Ended: {} · Tools: {} · Tokens: {} in / {} out",
                                                format_epoch_ms(r.started_at_epoch_ms),
                                                format_epoch_ms(r.ended_at_epoch_ms),
                                                if r.status == RunStatus::Failed && r.tool_call_count == 0 && r.error_kind.as_deref() != Some("no_service") { "unknown".into() } else { r.tool_call_count.to_string() },
                                                r.input_tokens.map(|n| n.to_string()).unwrap_or_else(|| "—".into()),
                                                r.output_tokens.map(|n| n.to_string()).unwrap_or_else(|| "—".into()),
                                            );
                                            el.child(
                                                div()
                                                    .w_full()
                                                    .pt(px(6.0))
                                                    .border_t_1()
                                                    .border_color(line)
                                                    .font_family("JetBrains Mono")
                                                    .text_size(px(11.0))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(tok_info),
                                            )
                                        })
                                })),
                        )
                        // World Actions & Undo Receipts section (reading ctrl.trust_ledger)
                        .child(render_world_actions_section(ctrl, &trust_entries, palette, line, sem))
                        // Heartbeat Log / Status Panel
                        .when(show_heartbeat_panel, |page| {
                            page.child(
                                card_plate(palette)
                                    .w_full()
                                    .min_w_0()
                                    .p(px(GestuSpacing::XL))
                                    .flex()
                                    .flex_col()
                                    .gap(px(GestuSpacing::MD))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(10.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(GestuSpacing::MD))
                                                    .child(row_icon_tile(
                                                        palette,
                                                        IconName::Activity,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(15.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(argb_to_hsla(
                                                                palette.on_background,
                                                            ))
                                                            .child("Heartbeat Status & Log"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .px(px(10.0))
                                                    .py(px(4.0))
                                                    .rounded(px(GestuRadius::PILL))
                                                    .bg(if hb_cfg.enabled {
                                                        argb_to_hsla(sem.status_ok_container)
                                                    } else {
                                                        argb_to_hsla(palette.surface_container_high)
                                                    })
                                                    .border_1()
                                                    .border_color(if hb_cfg.enabled {
                                                        argb_alpha(sem.status_ok, 0.40)
                                                    } else {
                                                        line
                                                    })
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if hb_cfg.enabled {
                                                        argb_to_hsla(sem.on_status_ok_container)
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
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .child(format!(
                                                    "Last heartbeat: {}",
                                                    format_epoch_ms(hb_cfg.last_heartbeat_epoch_ms)
                                                )),
                                        )
                                    })
                                    .when(filtered_hb_logs.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .py(px(4.0))
                                                .text_size(px(12.5))
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .child("No heartbeat executions logged yet."),
                                        )
                                    })
                                    .children(filtered_hb_logs.into_iter().take(12).map(|entry| {
                                        let dot = if entry.success {
                                            sem.status_ok
                                        } else {
                                            palette.error
                                        };
                                        let detail = entry.error.unwrap_or_else(|| {
                                            "Heartbeat check completed cleanly".into()
                                        });
                                        div()
                                            .w_full()
                                            .px(px(12.0))
                                            .py(px(8.0))
                                            .rounded(px(GestuRadius::CONTROL))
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
                                                            .rounded(px(GestuRadius::PILL))
                                                            .bg(argb_to_hsla(dot)),
                                                    )
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(px(12.5))
                                                            .text_color(argb_to_hsla(
                                                                palette.on_background,
                                                            ))
                                                            .child(detail),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family("JetBrains Mono")
                                                    .text_size(px(11.0))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(format_epoch_ms(
                                                        entry.timestamp_epoch_ms,
                                                    )),
                                            )
                                    })),
                            )
                        })
                        // Commitments section
                        .child(
                            card_plate(palette)
                                .w_full()
                                .min_w_0()
                                .p(px(GestuSpacing::XL))
                                .flex()
                                .flex_col()
                                .gap(px(GestuSpacing::MD))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(GestuSpacing::MD))
                                        .child(row_icon_tile(palette, IconName::ListChecks))
                                        .child(
                                            div()
                                                .text_size(px(15.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(format!(
                                                    "Commitments ({})",
                                                    commitments.len()
                                                )),
                                        ),
                                )
                                .when(commitments.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .py(px(6.0))
                                            .text_size(px(13.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child("No commitments recorded yet."),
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
                                        .rounded(px(GestuRadius::CHIP))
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
                                                        .text_color(argb_to_hsla(
                                                            palette.on_background,
                                                        ))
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
                                                            .px(px(11.0))
                                                            .py(px(5.0))
                                                            .rounded(px(GestuRadius::SMALL))
                                                            .bg(argb_to_hsla(
                                                                palette.primary_container,
                                                            ))
                                                            .flex()
                                                            .flex_row()
                                                            .items_center()
                                                            .gap(px(4.0))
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
                                                            .child(icon(
                                                                IconName::Check,
                                                                px(12.5),
                                                                argb_to_hsla(
                                                                    palette.on_primary_container,
                                                                ),
                                                            ))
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
                                                            .rounded(px(GestuRadius::SMALL))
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
                        // Quiet 90-day local retention footer
                        .child(
                            div()
                                .w_full()
                                .pt(px(GestuSpacing::SM))
                                .pb(px(GestuSpacing::MD))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .gap(px(6.0))
                                .child(icon(
                                    IconName::Shield,
                                    px(13.0),
                                    argb_alpha(palette.on_surface_variant, 0.72),
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(argb_alpha(palette.on_surface_variant, 0.72))
                                        .child(
                                            "90-day local retention · Activity logs, commitments, and world-action receipts stay encrypted on this PC.",
                                        ),
                                ),
                        ),
                ),
        )
}

fn render_world_actions_section(
    ctrl: &Arc<AppController>,
    entries: &[TrustLedgerEntry],
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    sem: GestuSemantics,
) -> impl IntoElement {
    card_plate(palette)
        .w_full()
        .min_w_0()
        .p(px(GestuSpacing::XL))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::MD))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GestuSpacing::MD))
                .child(row_icon_tile(palette, IconName::ShieldCheck))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!("World Actions & Undo Receipts ({})", entries.len())),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Audited tool executions, approvals, and reversible receipts from the trust ledger"),
                        ),
                ),
        )
        .when(entries.is_empty(), |el| {
            el.child(
                div()
                    .py(px(6.0))
                    .text_size(px(13.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("No world actions recorded yet. Approved external or filesystem tool actions appear here with receipts."),
            )
        })
        .children(entries.iter().take(20).cloned().map(|entry| {
            let outcome_lower = entry.outcome.to_ascii_lowercase();
            let (badge_bg, badge_fg, dot_col) = if outcome_lower.contains("deny")
                || outcome_lower.contains("fail")
                || outcome_lower.contains("block")
                || outcome_lower.contains("error")
            {
                (
                    palette.error_container,
                    palette.on_error_container,
                    palette.error,
                )
            } else if outcome_lower.contains("dry")
                || outcome_lower.contains("undo")
                || outcome_lower.contains("revert")
            {
                (
                    sem.status_warn_container,
                    sem.on_status_warn_container,
                    sem.status_warn,
                )
            } else {
                (
                    sem.status_ok_container,
                    sem.on_status_ok_container,
                    sem.status_ok,
                )
            };

            let reverted = is_receipt_reverted(&entry.id)
                || entry.event_type.eq_ignore_ascii_case("undo_receipt");
            let can_undo = !reverted
                && !outcome_lower.contains("deny")
                && !outcome_lower.contains("fail")
                && !outcome_lower.contains("block");
            let ctrl_undo = ctrl.clone();
            let entry_id = entry.id.clone();
            let entry_label = entry.label.clone();
            let entry_family = entry.family.clone();

            div()
                .w_full()
                .min_w_0()
                .p(px(12.0))
                .rounded(px(GestuRadius::CHIP))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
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
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .flex_shrink_0()
                                        .rounded(px(GestuRadius::PILL))
                                        .bg(argb_to_hsla(dot_col)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(entry.label),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(7.0))
                                        .py(px(1.5))
                                        .rounded(px(GestuRadius::SNUG))
                                        .bg(argb_to_hsla(badge_bg))
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(badge_fg))
                                        .child(if reverted {
                                            "Undone".to_string()
                                        } else {
                                            entry.outcome
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .font_family("JetBrains Mono")
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!(
                                    "{} · {} · {}",
                                    entry.family,
                                    entry.actor,
                                    format_epoch_ms(entry.timestamp_epoch_ms)
                                )),
                        )
                        .when_some(entry.detail, |col, d| {
                            col.child(
                                div()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(argb_alpha(palette.on_surface_variant, 0.88))
                                    .child(d),
                            )
                        }),
                )
                .when(can_undo, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!("trust-undo-{entry_id}")))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.surface_container_high))
                            .border_1()
                            .border_color(line)
                            .hover(|s| s.bg(argb_to_hsla(palette.secondary_container)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(argb_to_hsla(palette.on_background))
                            .on_click(move |_, _, cx| {
                                mark_receipt_reverted(entry_id.clone());
                                ctrl_undo.trust_ledger.append(TrustLedgerEntry {
                                    id: Uuid::new_v4().to_string(),
                                    timestamp_epoch_ms: Utc::now().timestamp_millis(),
                                    event_type: "undo_receipt".into(),
                                    family: entry_family.clone(),
                                    trigger: "user_undo".into(),
                                    actor: "user".into(),
                                    authority: "interactive".into(),
                                    outcome: "reverted".into(),
                                    label: format!("Reverted: {entry_label}"),
                                    run_id: None,
                                    detail: Some(format!("Undo receipt for action {entry_id}")),
                                });
                                cx.refresh_windows();
                            })
                            .child(icon(
                                IconName::Undo2,
                                px(12.5),
                                argb_to_hsla(palette.on_surface_variant),
                            ))
                            .child("Undo"),
                    )
                })
        }))
}

fn format_epoch_ms(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|dt| {
            let local: DateTime<Local> = dt.into();
            local.format("%Y-%m-%d %H:%M").to_string()
        })
        .unwrap_or_else(|| "—".into())
}

pub(crate) fn format_duration_ms(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn stat_card(
    label: &'static str,
    value: &str,
    glyph: IconName,
    accent: u32,
    palette: &GestuPalette,
) -> impl IntoElement {
    card_plate(palette)
        .flex_1()
        .min_w_0()
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(label),
                )
                .child(icon(glyph, px(14.0), argb_to_hsla(accent))),
        )
        .child(
            div()
                .text_size(px(22.0))
                .font_weight(FontWeight::BOLD)
                .text_color(argb_to_hsla(accent))
                .child(value.to_string()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_legacy_scheduled_errors_without_claiming_a_cause() {
        let category = |text| incident(text, Some("turn_error"), RunStatus::Failed).0;
        assert_eq!(
            category("Connection failed, CUDA Safe Mode"),
            "Local engine interruption"
        );
        assert_eq!(
            category("Provider error, llama-server"),
            "Local server error"
        );
        assert_eq!(
            category("Bad request 400, exceeded context"),
            "Context limit"
        );
        assert_eq!(
            category("HTTP 402 provider credit exhausted"),
            "Provider credit"
        );
        assert_eq!(category("unknown"), "Run failed");
    }

    #[test]
    fn formats_activity_durations_cleanly() {
        assert_eq!(format_duration_ms(0), "0ms");
        assert_eq!(format_duration_ms(420), "420ms");
        assert_eq!(format_duration_ms(1420), "1.4s");
        assert_eq!(format_duration_ms(125_000), "2m 5s");
    }

    #[test]
    fn plain_summary_extracts_provider_message() {
        let raw = "Provider error: HTTP 402: {\n  \"error\": {\n    \"code\": 402,\n    \"message\": \"Your prepayment credits are depleted. Please go to AI Studio\"\n  }\n}";
        assert_eq!(
            plain_summary(raw),
            "Your prepayment credits are depleted. Please go to AI Studio"
        );
        assert_eq!(plain_summary("{\"message\": \"hi  there\"}"), "hi there");
        assert_eq!(plain_summary("{\"error\": \"boom\"}"), "boom");
    }

    #[test]
    fn plain_summary_falls_back_to_first_line() {
        assert_eq!(plain_summary("  plain text  "), "plain text");
        assert_eq!(
            plain_summary("first line\nsecond line ignored"),
            "first line"
        );
        assert_eq!(plain_summary(""), "");
        assert_eq!(plain_summary("{not json"), "{not json");
    }
}
