//! Usage & Telemetry screen — Token volume, cache savings, cost, speed & model breakdown.
//!
//! Mirrors Android's `StatsScreen.kt` with 4 sliding time windows, 8+ formatted KPI cards in a
//! 4-column desktop grid, per-model breakdown bars using `GestuDataPalette`, and collapsible
//! newest-first response history grouped by hour/day/month.

use crate::turn_runtime::{lock_recover, read_recover};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
use gestu_llm::pricing::{
    display_model_name, estimate_cache_savings_usd, estimate_cost_usd, format_cost_usd,
};
use gestu_storage::models::ResponseStat;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuDataPalette, GestuRadius, GestuSemantics, GestuSpacing, card_plate, page_header,
    row_icon_tile,
};

// ---------------------------------------------------------------------------
// Time Windows & Pure Aggregation Models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StatsInterval {
    #[default]
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl StatsInterval {
    pub const ALL: &'static [Self] = &[Self::Daily, Self::Weekly, Self::Monthly, Self::Yearly];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Daily => "Daily (24h)",
            Self::Weekly => "Weekly (7d)",
            Self::Monthly => "Monthly (30d)",
            Self::Yearly => "Yearly (365d)",
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Yearly => "yearly",
        }
    }

    pub const fn window_ms(self) -> i64 {
        match self {
            Self::Daily => 24 * 60 * 60 * 1000,
            Self::Weekly => 7 * 24 * 60 * 60 * 1000,
            Self::Monthly => 30 * 24 * 60 * 60 * 1000,
            Self::Yearly => 365 * 24 * 60 * 60 * 1000,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelBreakdownRow {
    pub model_name: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_tokens: i64,
    pub count: usize,
    pub avg_speed: f64,
    pub est_cost_usd: Option<f64>,
    pub percentage: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatsSummary {
    pub response_count: usize,
    pub total_input: i64,
    pub total_output: i64,
    pub total_tokens: i64,
    pub total_cache_hit: i64,
    pub total_cache_miss: i64,
    pub cache_hit_pct: u32,
    pub total_est_cost_usd: f64,
    pub total_cache_savings_usd: f64,
    pub avg_duration_ms: i64,
    pub avg_speed_tps: f64,
    pub models: Vec<ModelBreakdownRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryGroup {
    pub key: i64,
    pub title: String,
    pub total_input: i64,
    pub total_output: i64,
    pub latest_ts_ms: i64,
    pub entries: Vec<ResponseStat>,
}

/// Computes effective tokens/sec for a single response stat.
pub fn effective_tps(stat: &ResponseStat) -> f64 {
    if let Some(tps) = stat.tokens_per_second
        && tps.is_finite()
        && tps > 0.0
    {
        return tps;
    }
    if stat.output_tokens > 0 && stat.duration_ms > 0 {
        (stat.output_tokens as f64) / ((stat.duration_ms as f64) / 1000.0)
    } else {
        0.0
    }
}

/// Filters `stats` to rows at or after `cutoff_ms` and sorts newest-first.
pub fn filter_stats_newest_first(stats: &[ResponseStat], cutoff_ms: i64) -> Vec<ResponseStat> {
    let mut filtered: Vec<ResponseStat> = stats
        .iter()
        .filter(|s| s.timestamp_epoch_ms >= cutoff_ms)
        .cloned()
        .collect();
    filtered.sort_by(|a, b| b.timestamp_epoch_ms.cmp(&a.timestamp_epoch_ms));
    filtered
}

/// Normalizes a telemetry `(service_id, model_id)` pair for UI display, stripping local file
/// paths and `.gguf`/`.basalt` extensions via [`crate::model_picker::local_model_display_name`].
pub fn format_model_display_name(service_id: &str, model_id: &str) -> String {
    let trimmed = model_id.trim();
    if !trimmed.is_empty() {
        let lower = trimmed.to_ascii_lowercase();
        let is_local_or_path = service_id
            .eq_ignore_ascii_case(crate::model_picker::LOCAL_SERVICE_ID)
            || lower.ends_with(".gguf")
            || lower.ends_with(".basalt")
            || trimmed.contains('\\')
            || trimmed.contains('/');
        if is_local_or_path {
            let normalized = crate::model_picker::local_model_display_name(trimmed);
            if !normalized.is_empty() && normalized != "No model selected" {
                return normalized;
            }
        }
    }
    let label = display_model_name(service_id, trimmed);
    if label.is_empty() {
        "Unknown model".to_string()
    } else {
        label
    }
}

/// Aggregates KPI metrics and per-model breakdown rows from filtered response stats.
pub fn aggregate_stats(filtered: &[ResponseStat]) -> StatsSummary {
    let response_count = filtered.len();
    let total_input: i64 = filtered.iter().map(|s| s.input_tokens.max(0)).sum();
    let total_output: i64 = filtered.iter().map(|s| s.output_tokens.max(0)).sum();
    let total_tokens = total_input + total_output;
    let total_cache_hit: i64 = filtered.iter().map(|s| s.cache_hit_tokens.max(0)).sum();
    let total_cache_miss: i64 = filtered.iter().map(|s| s.cache_miss_tokens.max(0)).sum();

    let cache_denom = if total_cache_hit + total_cache_miss > 0 {
        total_cache_hit + total_cache_miss
    } else {
        total_input
    };
    let cache_hit_pct = if cache_denom > 0 && total_cache_hit > 0 {
        ((total_cache_hit as f64 / cache_denom as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u32
    } else {
        0
    };

    let total_est_cost_usd: f64 = filtered
        .iter()
        .filter_map(|s| {
            estimate_cost_usd(
                &s.service_id,
                &s.model_id,
                s.input_tokens,
                s.output_tokens,
                s.cache_hit_tokens,
            )
        })
        .sum();
    let total_cache_savings_usd: f64 = filtered
        .iter()
        .map(|s| estimate_cache_savings_usd(&s.service_id, &s.model_id, s.cache_hit_tokens))
        .sum();

    let avg_duration_ms = if response_count > 0 {
        let sum_dur: i64 = filtered.iter().map(|s| s.duration_ms.max(0)).sum();
        sum_dur / (response_count as i64)
    } else {
        0
    };

    let speeds: Vec<f64> = filtered
        .iter()
        .map(effective_tps)
        .filter(|&v| v > 0.0 && v.is_finite())
        .collect();
    let avg_speed_tps = if !speeds.is_empty() {
        speeds.iter().sum::<f64>() / (speeds.len() as f64)
    } else {
        0.0
    };

    let mut by_model: HashMap<String, Vec<&ResponseStat>> = HashMap::new();
    for stat in filtered {
        let key = format_model_display_name(&stat.service_id, &stat.model_id);
        by_model.entry(key).or_default().push(stat);
    }

    let mut models: Vec<ModelBreakdownRow> = by_model
        .into_iter()
        .map(|(model_name, list)| {
            let input_tokens: i64 = list.iter().map(|s| s.input_tokens.max(0)).sum();
            let output_tokens: i64 = list.iter().map(|s| s.output_tokens.max(0)).sum();
            let m_total = input_tokens + output_tokens;
            let m_speeds: Vec<f64> = list
                .iter()
                .map(|s| effective_tps(s))
                .filter(|&v| v > 0.0 && v.is_finite())
                .collect();
            let avg_speed = if !m_speeds.is_empty() {
                m_speeds.iter().sum::<f64>() / (m_speeds.len() as f64)
            } else {
                0.0
            };
            let mut cost_sum = 0.0;
            let mut has_cost = false;
            for s in &list {
                if let Some(c) = estimate_cost_usd(
                    &s.service_id,
                    &s.model_id,
                    s.input_tokens,
                    s.output_tokens,
                    s.cache_hit_tokens,
                ) {
                    cost_sum += c;
                    has_cost = true;
                }
            }
            let percentage = if total_tokens > 0 {
                (m_total as f32) / (total_tokens as f32)
            } else {
                0.0
            };
            ModelBreakdownRow {
                model_name,
                input_tokens,
                output_tokens,
                total_tokens: m_total,
                count: list.len(),
                avg_speed,
                est_cost_usd: has_cost.then_some(cost_sum),
                percentage,
            }
        })
        .collect();
    models.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| a.model_name.cmp(&b.model_name))
    });

    StatsSummary {
        response_count,
        total_input,
        total_output,
        total_tokens,
        total_cache_hit,
        total_cache_miss,
        cache_hit_pct,
        total_est_cost_usd,
        total_cache_savings_usd,
        avg_duration_ms,
        avg_speed_tps,
        models,
    }
}

/// Groups newest-first `filtered` stats into local-time buckets by hour (Daily), day (Weekly/Monthly),
/// or month (Yearly), sorted newest-first.
pub fn build_history_groups(
    filtered: &[ResponseStat],
    interval: StatsInterval,
) -> Vec<HistoryGroup> {
    let mut grouped: BTreeMap<i64, (String, Vec<ResponseStat>)> = BTreeMap::new();

    for stat in filtered {
        let local: DateTime<Local> = Local
            .timestamp_millis_opt(stat.timestamp_epoch_ms)
            .single()
            .unwrap_or_else(Local::now);
        let (key, title) = match interval {
            StatsInterval::Daily => {
                let y = i64::from(local.year());
                let m = i64::from(local.month());
                let d = i64::from(local.day());
                let h = i64::from(local.hour());
                let next_h = (local.hour() + 1) % 24;
                let key = ((y * 10_000 + m * 100 + d) * 100) + h;
                let title = format!(
                    "{} {:02}:00 – {:02}:00",
                    local.format("%d %b"),
                    local.hour(),
                    next_h
                );
                (key, title)
            }
            StatsInterval::Weekly | StatsInterval::Monthly => {
                let y = i64::from(local.year());
                let m = i64::from(local.month());
                let d = i64::from(local.day());
                let key = y * 10_000 + m * 100 + d;
                let title = local.format("%d %b %Y").to_string();
                (key, title)
            }
            StatsInterval::Yearly => {
                let y = i64::from(local.year());
                let m = i64::from(local.month());
                let key = y * 100 + m;
                let title = local.format("%B %Y").to_string();
                (key, title)
            }
        };
        grouped
            .entry(key)
            .or_insert_with(|| (title, Vec::new()))
            .1
            .push(stat.clone());
    }

    let mut groups: Vec<HistoryGroup> = grouped
        .into_iter()
        .map(|(key, (title, mut entries))| {
            entries.sort_by(|a, b| b.timestamp_epoch_ms.cmp(&a.timestamp_epoch_ms));
            let total_input: i64 = entries.iter().map(|s| s.input_tokens.max(0)).sum();
            let total_output: i64 = entries.iter().map(|s| s.output_tokens.max(0)).sum();
            let latest_ts_ms = entries
                .iter()
                .map(|s| s.timestamp_epoch_ms)
                .max()
                .unwrap_or(0);
            HistoryGroup {
                key,
                title,
                total_input,
                total_output,
                latest_ts_ms,
                entries,
            }
        })
        .collect();
    groups.sort_by(|a, b| b.latest_ts_ms.cmp(&a.latest_ts_ms));
    groups
}

/// Compact token formatting matching Android `StatsScreen.kt` (truncating to 1 decimal).
pub fn format_tokens(count: i64) -> String {
    let c = count.max(0);
    if c >= 1_000_000 {
        let tenths = (c / 100_000) as f64 / 10.0;
        format!("{tenths:.1}M")
    } else if c >= 1_000 {
        let tenths = (c / 100) as f64 / 10.0;
        format!("{tenths:.1}k")
    } else {
        c.to_string()
    }
}

/// Compact duration formatting matching Android `StatsScreen.kt`.
pub fn format_duration_ms(ms: i64) -> String {
    let m = ms.max(0);
    if m >= 1_000 {
        let tenths = (m / 100) as f64 / 10.0;
        format!("{tenths:.1}s")
    } else {
        format!("{m}ms")
    }
}

// ---------------------------------------------------------------------------
// Local View State
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct StatsViewState {
    interval: StatsInterval,
    expanded_groups: HashSet<i64>,
    expanded_seeded_for: Option<(StatsInterval, Option<i64>)>,
    confirm_reset: bool,
}

static STATS_STATE: OnceLock<Mutex<StatsViewState>> = OnceLock::new();

fn stats_state() -> &'static Mutex<StatsViewState> {
    STATS_STATE.get_or_init(|| Mutex::new(StatsViewState::default()))
}

fn load_effective_stats(ctrl: &Arc<AppController>) -> (Vec<ResponseStat>, bool) {
    let stored = ctrl.settings.response_stats();
    if !stored.is_empty() {
        return (stored, false);
    }
    // Read-only fallback: aggregate `PersistedMessage.stat` from saved conversations
    let convs = read_recover(&ctrl.saved_conversations);
    let mut fallback: Vec<ResponseStat> = convs
        .iter()
        .flat_map(|conv| conv.messages.iter())
        .filter_map(|msg| msg.stat.clone())
        .collect();
    fallback.sort_by(|a, b| b.timestamp_epoch_ms.cmp(&a.timestamp_epoch_ms));
    let has_fallback = !fallback.is_empty();
    (fallback, has_fallback)
}

// ---------------------------------------------------------------------------
// Public Entrypoint (exact signature required by shell.rs)
// ---------------------------------------------------------------------------

pub fn render_stats(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    _cx_app: &gpui_kit::App,
) -> impl IntoElement {
    crate::ui::studio::register_controller(Arc::clone(ctrl));

    let (all_stats, from_fallback) = load_effective_stats(ctrl);
    let now_ms = Utc::now().timestamp_millis();

    let (interval, confirm_reset) = {
        let st = lock_recover(&stats_state());
        (st.interval, st.confirm_reset)
    };

    let cutoff_ms = now_ms - interval.window_ms();
    let filtered = filter_stats_newest_first(&all_stats, cutoff_ms);
    let summary = aggregate_stats(&filtered);
    let groups = build_history_groups(&filtered, interval);

    // Ensure the first bucket is expanded by default whenever the interval changes
    let first_key = groups.first().map(|g| g.key);
    let expanded_snapshot: HashSet<i64> = {
        let mut st = lock_recover(&stats_state());
        let seed_sig = (interval, first_key);
        if st.expanded_seeded_for != Some(seed_sig) {
            st.expanded_groups.clear();
            if let Some(k) = first_key {
                st.expanded_groups.insert(k);
            }
            st.expanded_seeded_for = Some(seed_sig);
        }
        st.expanded_groups.clone()
    };

    let line = hairline(palette);
    let ctrl_reset = ctrl.clone();
    let has_stored_stats = !ctrl.settings.response_stats().is_empty();

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .bg(argb_to_hsla(palette.background))
        .child(
            div()
                .w_full()
                .max_w(px(960.0))
                .mx_auto()
                .px(px(GestuSpacing::XXL))
                .py(px(GestuSpacing::XXL))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::XL))
                // Header row + two-click Reset Stats
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_start()
                        .justify_between()
                        .gap(px(GestuSpacing::MD))
                        .child(page_header(
                            "Usage & Telemetry",
                            "Token volume, cache savings, estimated cost & per-model speed",
                            palette,
                        ))
                        .when(has_stored_stats, |hdr| {
                            hdr.child(if confirm_reset {
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("stats-reset-confirm")
                                            .cursor_pointer()
                                            .px(px(11.0))
                                            .py(px(6.0))
                                            .rounded(px(GestuRadius::SMALL))
                                            .bg(argb_to_hsla(palette.error))
                                            .hover(|s| s.opacity(0.90))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_error))
                                            .on_click(move |_, _, app| {
                                                ctrl_reset.settings.clear_response_stats();
                                                let mut st = lock_recover(&stats_state());
                                                st.confirm_reset = false;
                                                st.expanded_groups.clear();
                                                st.expanded_seeded_for = None;
                                                let _ = ctrl_reset.ui_tx.send(
                                                    UiNotification::StatusMessage(
                                                        "Usage telemetry stats cleared".to_string(),
                                                    ),
                                                );
                                                app.refresh_windows();
                                            })
                                            .child("Confirm reset?"),
                                    )
                                    .child(
                                        div()
                                            .id("stats-reset-cancel")
                                            .cursor_pointer()
                                            .px(px(9.0))
                                            .py(px(6.0))
                                            .rounded(px(GestuRadius::SMALL))
                                            .bg(argb_to_hsla(palette.surface_container))
                                            .border_1()
                                            .border_color(line)
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .on_click(|_, _, app| {
                                                lock_recover(&stats_state()).confirm_reset = false;
                                                app.refresh_windows();
                                            })
                                            .child("Cancel"),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .id("stats-reset-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(6.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .border_1()
                                    .border_color(line)
                                    .hover(|s| s.bg(argb_alpha(palette.error, 0.12)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(12.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .on_click(|_, _, app| {
                                        lock_recover(&stats_state()).confirm_reset = true;
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::RotateCcw,
                                        px(13.0),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child("Reset stats")
                                    .into_any_element()
                            })
                        }),
                )
                // 4 Time Range Chips (Frost selected state)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(GestuSpacing::SM))
                                .children(StatsInterval::ALL.iter().copied().map(|win| {
                                    let is_sel = interval == win;
                                    div()
                                        .id(SharedString::from(format!("stats-win-{}", win.key())))
                                        .cursor_pointer()
                                        .px(px(13.0))
                                        .py(px(7.0))
                                        .rounded(px(GestuRadius::PILL))
                                        .bg(if is_sel {
                                            argb_to_hsla(palette.secondary_container)
                                        } else {
                                            argb_to_hsla(palette.surface_container)
                                        })
                                        .border_1()
                                        .border_color(if is_sel {
                                            argb_alpha(palette.secondary, 0.55)
                                        } else {
                                            line
                                        })
                                        .hover(|s| s.opacity(0.92))
                                        .text_size(px(12.0))
                                        .font_weight(if is_sel {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if is_sel {
                                            argb_to_hsla(palette.on_secondary_container)
                                        } else {
                                            argb_to_hsla(palette.on_background)
                                        })
                                        .on_click(move |_, _, app| {
                                            let mut st = lock_recover(&stats_state());
                                            st.interval = win;
                                            st.confirm_reset = false;
                                            app.refresh_windows();
                                        })
                                        .child(win.label())
                                })),
                        )
                        .when(from_fallback, |el| {
                            el.child(
                                div()
                                    .font_family("JetBrains Mono")
                                    .text_size(px(10.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("Aggregated from saved chats"),
                            )
                        }),
                )
                // Body: Distinct empty states vs full KPI + Model Breakdown + History
                .child(if all_stats.is_empty() {
                    render_empty_lifetime(palette).into_any_element()
                } else if filtered.is_empty() {
                    render_empty_window(interval, palette).into_any_element()
                } else {
                    render_stats_dashboard(palette, &summary, &groups, &expanded_snapshot)
                        .into_any_element()
                }),
        )
}

fn render_empty_lifetime(palette: &GestuPalette) -> impl IntoElement {
    card_plate(palette)
        .w_full()
        .p(px(GestuSpacing::XXXL))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(GestuSpacing::SM))
        .child(row_icon_tile(palette, IconName::ChartColumn))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("No usage telemetry yet"),
        )
        .child(
            div()
                .max_w(px(420.0))
                .text_center()
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("Send a message in Chat and Gestu will track token volume, prompt cache savings, estimated cost, and generation speed locally here."),
        )
}

fn render_empty_window(interval: StatsInterval, palette: &GestuPalette) -> impl IntoElement {
    card_plate(palette)
        .w_full()
        .p(px(GestuSpacing::XXL))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(GestuSpacing::SM))
        .child(row_icon_tile(palette, IconName::Clock))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(format!("No activity in {}", interval.label())),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("Older responses exist outside this sliding window."),
        )
        .when(interval != StatsInterval::Yearly, |el| {
            el.child(
                div()
                    .id("stats-jump-yearly")
                    .cursor_pointer()
                    .mt(px(4.0))
                    .px(px(13.0))
                    .py(px(7.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(palette.secondary_container))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_secondary_container))
                    .on_click(|_, _, app| {
                        lock_recover(&stats_state()).interval = StatsInterval::Yearly;
                        app.refresh_windows();
                    })
                    .child("View Yearly (365d)"),
            )
        })
}

fn render_stats_dashboard(
    palette: &GestuPalette,
    summary: &StatsSummary,
    groups: &[HistoryGroup],
    expanded_groups: &HashSet<i64>,
) -> impl IntoElement {
    let sem = GestuSemantics::for_palette(palette);
    let series = GestuDataPalette::series_hsla(palette);
    let line = hairline(palette);
    let has_cache_data = summary.total_cache_hit > 0 || summary.total_cache_miss > 0;

    let speed_str = if summary.avg_speed_tps > 0.0 {
        format!("{:.1} tok/s", summary.avg_speed_tps)
    } else {
        "—".to_string()
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::XL))
        // 4-Column Desktop KPI Grid (2 rows of 4 = 8 core KPIs + optional Cache Hit/Miss strip)
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(GestuSpacing::SM))
                        .child(kpi_card(
                            "Total tokens",
                            &format_tokens(summary.total_tokens),
                            None,
                            None,
                            palette,
                        ))
                        .child(kpi_card(
                            "Responses",
                            &summary.response_count.to_string(),
                            None,
                            None,
                            palette,
                        ))
                        .child(kpi_card(
                            "Input tokens",
                            &format_tokens(summary.total_input),
                            Some(IconName::TrendingUp),
                            None,
                            palette,
                        ))
                        .child(kpi_card(
                            "Output tokens",
                            &format_tokens(summary.total_output),
                            Some(IconName::TrendingDown),
                            None,
                            palette,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(GestuSpacing::SM))
                        .child(kpi_card(
                            "Est. cost",
                            &format_cost_usd(summary.total_est_cost_usd),
                            None,
                            None,
                            palette,
                        ))
                        .child(kpi_card(
                            "Cache savings",
                            &format_cost_usd(summary.total_cache_savings_usd),
                            Some(IconName::Zap),
                            if summary.total_cache_savings_usd > 0.0 {
                                Some(argb_to_hsla(sem.status_ok))
                            } else {
                                None
                            },
                            palette,
                        ))
                        .child(kpi_card(
                            "Avg duration",
                            &format_duration_ms(summary.avg_duration_ms),
                            Some(IconName::Clock),
                            None,
                            palette,
                        ))
                        .child(kpi_card(
                            "Avg speed",
                            &speed_str,
                            Some(IconName::Gauge),
                            None,
                            palette,
                        )),
                )
                .when(has_cache_data, |el| {
                    el.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .gap(px(GestuSpacing::SM))
                            .child(kpi_card(
                                "Cache hits",
                                &format!(
                                    "{} ({}%)",
                                    format_tokens(summary.total_cache_hit),
                                    summary.cache_hit_pct
                                ),
                                Some(IconName::CircleCheck),
                                Some(argb_to_hsla(sem.status_ok)),
                                palette,
                            ))
                            .child(kpi_card(
                                "Cache misses",
                                &format_tokens(summary.total_cache_miss),
                                None,
                                None,
                                palette,
                            ))
                            .child(div().flex_1().min_w_0())
                            .child(div().flex_1().min_w_0()),
                    )
                }),
        )
        // Model Breakdown Card
        .when(!summary.models.is_empty(), |el| {
            let mut rows_col = div().w_full().flex().flex_col().gap(px(GestuSpacing::MD));
            for (idx, m) in summary.models.iter().enumerate() {
                let bar_color = series[idx % series.len()];
                let pct_int = (m.percentage * 100.0).round() as u32;
                let mut meta_parts = vec![
                    format!(
                        "{} {}",
                        m.count,
                        if m.count == 1 {
                            "response"
                        } else {
                            "responses"
                        }
                    ),
                    format!("{} in", format_tokens(m.input_tokens)),
                    format!("{} out", format_tokens(m.output_tokens)),
                ];
                if m.avg_speed > 0.0 {
                    meta_parts.push(format!("{:.1} tok/s", m.avg_speed));
                }
                if let Some(cost) = m.est_cost_usd {
                    meta_parts.push(format_cost_usd(cost));
                }

                rows_col = rows_col.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(GestuSpacing::SM))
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
                                                .flex_shrink_0()
                                                .w(px(8.0))
                                                .h(px(8.0))
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(bar_color),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(m.model_name.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.primary))
                                        .child(format!(
                                            "{} ({pct_int}%)",
                                            format_tokens(m.total_tokens)
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(7.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.surface_container_highest))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(m.percentage.clamp(0.02, 1.0)))
                                        .rounded(px(GestuRadius::PILL))
                                        .bg(bar_color),
                                ),
                        )
                        .child(
                            div()
                                .font_family("JetBrains Mono")
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(meta_parts.join(" · ")),
                        ),
                );
            }

            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(GestuSpacing::SM))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_background))
                            .child("Model Breakdown"),
                    )
                    .child(
                        card_plate(palette)
                            .w_full()
                            .p(px(GestuSpacing::LG))
                            .child(rows_col),
                    ),
            )
        })
        // Collapsible Response History
        .when(!groups.is_empty(), |el| {
            let mut list = div().w_full().flex().flex_col().gap(px(GestuSpacing::SM));
            for group in groups {
                let is_open = expanded_groups.contains(&group.key);
                let gkey = group.key;
                let total_tok = group.total_input + group.total_output;
                let resp_label = if group.entries.len() == 1 {
                    "1 response".to_string()
                } else {
                    format!("{} responses", group.entries.len())
                };

                let mut group_card = card_plate(palette)
                    .w_full()
                    .p(px(GestuSpacing::MD))
                    .flex()
                    .flex_col()
                    .gap(px(GestuSpacing::SM))
                    .child(
                        div()
                            .id(SharedString::from(format!("stats-group-{}", group.key)))
                            .cursor_pointer()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(GestuSpacing::MD))
                            .on_click(move |_, _, app| {
                                let mut st = lock_recover(&stats_state());
                                if !st.expanded_groups.remove(&gkey) {
                                    st.expanded_groups.insert(gkey);
                                }
                                app.refresh_windows();
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(group.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .font_family("JetBrains Mono")
                                            .text_size(px(11.5))
                                            .text_color(argb_to_hsla(palette.primary))
                                            .child(format!(
                                                "{} tokens ({} in · {} out) · {resp_label}",
                                                format_tokens(total_tok),
                                                format_tokens(group.total_input),
                                                format_tokens(group.total_output),
                                            )),
                                    ),
                            )
                            .child(icon(
                                if is_open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                },
                                px(15.0),
                                argb_to_hsla(palette.on_surface_variant),
                            )),
                    );

                if is_open {
                    let mut entries_col = div()
                        .w_full()
                        .pt(px(GestuSpacing::SM))
                        .border_t_1()
                        .border_color(line)
                        .flex()
                        .flex_col()
                        .gap(px(6.0));

                    for stat in &group.entries {
                        let time_str = Local
                            .timestamp_millis_opt(stat.timestamp_epoch_ms)
                            .single()
                            .map(|dt| dt.format("%H:%M:%S").to_string())
                            .unwrap_or_else(|| "—".to_string());
                        let model_label =
                            format_model_display_name(&stat.service_id, &stat.model_id);
                        let tot = stat.input_tokens.max(0) + stat.output_tokens.max(0);
                        let mut parts = vec![format!(
                            "{} in + {} out ({} tok)",
                            stat.input_tokens.max(0),
                            stat.output_tokens.max(0),
                            tot
                        )];
                        if stat.cache_hit_tokens > 0 || stat.cache_miss_tokens > 0 {
                            let denom = (stat.cache_hit_tokens + stat.cache_miss_tokens)
                                .max(stat.input_tokens)
                                .max(1);
                            let pct = ((stat.cache_hit_tokens.max(0) as f64 / denom as f64) * 100.0)
                                .round() as u32;
                            parts.push(format!("cache {pct}%"));
                        }
                        if let Some(cost) = estimate_cost_usd(
                            &stat.service_id,
                            &stat.model_id,
                            stat.input_tokens,
                            stat.output_tokens,
                            stat.cache_hit_tokens,
                        ) {
                            parts.push(format_cost_usd(cost));
                        }
                        parts.push(format_duration_ms(stat.duration_ms));
                        let tps = effective_tps(stat);
                        if tps > 0.0 {
                            parts.push(format!("{tps:.1} tok/s"));
                        }

                        entries_col = entries_col.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .w_full()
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
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(model_label),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family("JetBrains Mono")
                                                .text_size(px(11.0))
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .child(time_str),
                                        ),
                                )
                                .child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(parts.join(" · ")),
                                ),
                        );
                    }
                    group_card = group_card.child(entries_col);
                }

                list = list.child(group_card);
            }

            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(GestuSpacing::SM))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_background))
                            .child("Response History"),
                    )
                    .child(list),
            )
        })
}

fn kpi_card(
    title: &'static str,
    value: &str,
    leading_icon: Option<IconName>,
    value_color: Option<gpui_kit::Hsla>,
    palette: &GestuPalette,
) -> impl IntoElement {
    card_plate(palette)
        .flex_1()
        .min_w(px(140.0))
        .p(px(GestuSpacing::MD))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .when_some(leading_icon, |el, ic| {
                    el.child(icon(ic, px(13.0), argb_to_hsla(palette.on_surface_variant)))
                })
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(title),
                ),
        )
        .child(
            div()
                .font_family("JetBrains Mono")
                .text_size(px(18.0))
                .font_weight(FontWeight::BOLD)
                .text_color(value_color.unwrap_or_else(|| argb_to_hsla(palette.primary)))
                .child(value.to_string()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_stat(
        service: &str,
        model: &str,
        in_tok: i64,
        out_tok: i64,
        cache_hit: i64,
        cache_miss: i64,
        dur_ms: i64,
        tps: Option<f64>,
        ts_ms: i64,
    ) -> ResponseStat {
        ResponseStat {
            service_id: service.into(),
            model_id: model.into(),
            input_tokens: in_tok,
            output_tokens: out_tok,
            duration_ms: dur_ms,
            timestamp_epoch_ms: ts_ms,
            cache_hit_tokens: cache_hit,
            cache_miss_tokens: cache_miss,
            tokens_per_second: tps,
        }
    }

    #[test]
    fn formats_tokens_and_durations_compactly() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1_250), "1.2k");
        assert_eq!(format_tokens(999_999), "999.9k");
        assert_eq!(format_tokens(1_500_000), "1.5M");

        assert_eq!(format_duration_ms(420), "420ms");
        assert_eq!(format_duration_ms(1_450), "1.4s");
        assert_eq!(format_duration_ms(12_000), "12.0s");
    }

    #[test]
    fn aggregates_kpis_cache_savings_and_sorted_model_breakdown() {
        let now = Local
            .with_ymd_and_hms(2026, 6, 15, 14, 30, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let stats = vec![
            mk_stat(
                "anthropic",
                "claude-sonnet-4",
                10_000,
                2_000,
                6_000,
                4_000,
                2_000,
                Some(40.0),
                now - 5_000,
            ),
            mk_stat(
                "anthropic",
                "claude-sonnet-4",
                5_000,
                1_000,
                2_000,
                3_000,
                1_000,
                Some(50.0),
                now - 10_000,
            ),
            mk_stat(
                "openai",
                "gpt-4o-mini",
                2_000,
                500,
                0,
                2_000,
                500,
                None,
                now - 20_000,
            ),
        ];

        let filtered = filter_stats_newest_first(&stats, now - StatsInterval::Daily.window_ms());
        assert_eq!(filtered.len(), 3);
        assert!(filtered[0].timestamp_epoch_ms > filtered[2].timestamp_epoch_ms);

        let sum = aggregate_stats(&filtered);
        assert_eq!(sum.response_count, 3);
        assert_eq!(sum.total_input, 17_000);
        assert_eq!(sum.total_output, 3_500);
        assert_eq!(sum.total_tokens, 20_500);
        assert_eq!(sum.total_cache_hit, 8_000);
        assert_eq!(sum.total_cache_miss, 9_000);
        assert_eq!(sum.cache_hit_pct, 47); // 8000 / 17000 = 47.05%
        assert!(sum.total_est_cost_usd > 0.0);
        assert!(sum.total_cache_savings_usd > 0.0);
        assert_eq!(sum.avg_duration_ms, 1_166);
        assert!(sum.avg_speed_tps > 0.0);

        assert_eq!(sum.models.len(), 2);
        assert_eq!(sum.models[0].model_name, "claude-sonnet-4");
        assert_eq!(sum.models[0].total_tokens, 18_000);
        assert_eq!(sum.models[1].model_name, "gpt-4o-mini");
        assert_eq!(sum.models[1].total_tokens, 2_500);
    }

    #[test]
    fn builds_history_groups_newest_first_across_intervals() {
        let h14 = Local
            .with_ymd_and_hms(2026, 6, 15, 14, 15, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let h15 = Local
            .with_ymd_and_hms(2026, 6, 15, 15, 10, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let prev_day = Local
            .with_ymd_and_hms(2026, 6, 14, 11, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();

        let stats = vec![
            mk_stat("openai", "gpt-4o", 100, 50, 0, 0, 500, Some(20.0), h15),
            mk_stat("openai", "gpt-4o", 200, 100, 0, 0, 600, Some(25.0), h14),
            mk_stat(
                "openai",
                "gpt-4o",
                300,
                150,
                0,
                0,
                700,
                Some(30.0),
                prev_day,
            ),
        ];

        let daily_groups = build_history_groups(&stats[..2], StatsInterval::Daily);
        assert_eq!(daily_groups.len(), 2);
        assert!(daily_groups[0].latest_ts_ms > daily_groups[1].latest_ts_ms);

        let weekly_groups = build_history_groups(&stats, StatsInterval::Weekly);
        assert_eq!(weekly_groups.len(), 2);
        assert_eq!(weekly_groups[0].entries.len(), 2);
        assert_eq!(weekly_groups[0].total_input, 300);
        assert_eq!(weekly_groups[1].entries.len(), 1);

        let yearly_groups = build_history_groups(&stats, StatsInterval::Yearly);
        assert_eq!(yearly_groups.len(), 1);
        assert_eq!(yearly_groups[0].entries.len(), 3);
    }

    #[test]
    fn normalizes_local_file_paths_in_model_breakdown_and_display_name() {
        assert_eq!(
            format_model_display_name("litert", r"E:\Models\Ternary-Bonsai-2.5-27B-Q2_0.gguf"),
            "Ternary-Bonsai-2.5-27B-Q2_0"
        );
        assert_eq!(
            format_model_display_name("litert", r"E:\Models\Inkling-2-Mini-NVFP4-q8.basalt"),
            "Inkling-2-Mini-NVFP4-q8"
        );
        assert_eq!(
            format_model_display_name("litert", r"E:\Models\Inkling-2-Mini"),
            "Inkling-2-Mini"
        );
        assert_eq!(
            format_model_display_name("openai-compatible", "/models/Qwen2.5-7B.gguf"),
            "Qwen2.5-7B"
        );
        assert_eq!(
            format_model_display_name("anthropic", "claude-sonnet-4"),
            "claude-sonnet-4"
        );
        assert_eq!(format_model_display_name("zai", "gestu-free"), "Gestu Free");

        let stats = vec![mk_stat(
            "litert",
            r"E:\Models\Ternary-Bonsai-2.5-27B-Q2_0.gguf",
            1000,
            250,
            0,
            0,
            2000,
            Some(50.0),
            1_700_000_000_000,
        )];
        let sum = aggregate_stats(&stats);
        assert_eq!(sum.models.len(), 1);
        assert_eq!(sum.models[0].model_name, "Ternary-Bonsai-2.5-27B-Q2_0");
    }
}
