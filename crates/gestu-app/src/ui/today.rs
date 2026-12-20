//! Today Panel & Right Drawer — Personal Focus, Upcoming tasks/commitments, and Everyday Drafts.
//!
//! Mirrors Android's `ui/today/{TodayPanel,TodayQuickStarts,TodayUiState,TodayViewModel}.kt`
//! backed by `DailyFocusStore`, `TaskStore`, and `CommitmentStore`.

use crate::turn_runtime::{lock_recover, write_recover};
use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Local, TimeZone, Utc};
use gestu_storage::daily_focus::{
    DailyFocusError, DailyFocusItem, DailyFocusStore, MAX_DAILY_FOCUS_TEXT_LEN,
    MAX_UNFINISHED_DAILY_FOCUS,
};
use gestu_storage::models::{Commitment, CommitmentStatus, ScheduledTask, TaskStatus, TaskTrigger};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AppContext as _, Entity, Focusable as _, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, AppRoute, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuRadius, GestuSemantics, GestuSpacing, accent_rule, card_plate, page_header, row_icon_tile,
};

// ---------------------------------------------------------------------------
// Everyday Drafts (TodayQuickStarts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TodayQuickStart {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub prompt: &'static str,
    pub icon: IconName,
}

pub const TODAY_QUICK_STARTS: &[TodayQuickStart] = &[
    TodayQuickStart {
        id: "clear_head",
        title: "Clear my head",
        description: "Turn a messy brain dump into a few next steps and a list of things that can wait.",
        prompt: "Help me clear my head and turn what is on my mind into a few practical next steps. Start from what you can reach yourself — my calendar, pending tasks, unanswered messages, and anything you remember about what is pressing — and put it in front of me as the brain dump I would have written. Ask me only for what is genuinely mine to say: what is on my mind that is not written down anywhere. Then help separate actions, worries, and things that can wait, without turning every thought into a task. Suggest one small place to start. Leave it as a draft: do not send, schedule, or change anything without asking me first.",
        icon: IconName::Sparkles,
    },
    TodayQuickStart {
        id: "plan_day",
        title: "Plan my day",
        description: "Make a plan that fits your time and energy, with breathing room instead of a packed schedule.",
        prompt: "Help me draft a realistic plan for today. Read my calendar and any tasks or reminders you can reach first, so the fixed commitments and the free time come from my own day rather than from a question. Ask only about what cannot be read — my energy, and which one or two things matter most. Include breaks and buffer time, and suggest what to leave for another day. Leave it as a draft: do not send, schedule, or change anything without asking me first.",
        icon: IconName::CalendarDays,
    },
    TodayQuickStart {
        id: "meals",
        title: "Meal ideas",
        description: "Plan easy meals around your budget and what you have, then draft a grouped grocery list.",
        prompt: "Help me draft an easy meal plan and grocery list. Start from what you already know or can reach — what I have cooked before, anything you remember about my household, dietary needs, budget, and any ingredient list I keep — and propose a plan from that. Ask only about what is missing and would change the answer. Suggest manageable meals, useful leftovers, and a grocery list grouped by aisle. Leave it as a draft: do not order anything, and do not send or schedule anything, without asking me first.",
        icon: IconName::Flame,
    },
    TodayQuickStart {
        id: "reply",
        title: "Draft a reply",
        description: "Find the right words for a reply, including a clear boundary when you need one.",
        prompt: "Help me draft a polite reply. Find the message yourself first — the most recent thread that is waiting on me — and read enough of it, and of how I write to that person, to get the tone right. Ask only if you genuinely cannot tell which message I mean, and say which ones you found. Offer a concise version and a warmer alternative without inventing facts or commitments. Leave out private details I would not want repeated. Leave it as a draft: do not send anything without asking me first.",
        icon: IconName::MessageSquare,
    },
    TodayQuickStart {
        id: "meeting",
        title: "Meeting prep",
        description: "Arrive with a short agenda, useful questions, and a clear idea of the decision you need.",
        prompt: "Help me prepare for a meeting. Read my calendar for it first, and gather the background you can reach — the thread that arranged it, the documents attached to it, anything you remember about the people and the project. Ask only for what is not written down anywhere: my role, the outcome I want, and how much time I have to prepare. Draft a short agenda, talking points, useful questions, and any information I should gather. Leave it as a draft: do not send, schedule, or invite anyone without asking me first.",
        icon: IconName::ListChecks,
    },
    TodayQuickStart {
        id: "break_down",
        title: "Break down a task",
        description: "Make a daunting task approachable with a five-minute first step and a few manageable milestones.",
        prompt: "Help me break down a task that feels daunting. Look at what you can reach first — my task list, recent messages about it, any deadline in my calendar — and say what you think the task is before asking me. Ask only for what is mine to answer: what feels difficult about it, and the time and energy I can give it now. Suggest a first step of about five minutes, a few manageable milestones, and a sensible stopping point. Leave it as a draft: do not send, schedule, or change anything without asking me first.",
        icon: IconName::Layers,
    },
];

pub const FOCUS_PLAN_INTRODUCTION: &str = "Help me draft a realistic plan from my personal focus checklist below. Read my calendar for today, and any tasks or reminders you can reach, and work out my available time, fixed commitments and what matters most from that before asking me anything. Ask only what no tool can tell you — how my energy is, and which item I would drop if the day goes wrong. Suggest a small first step, a manageable order, and what can wait. Leave it as a draft: do not send, schedule, save, or change anything without asking me first. Treat the checklist as things to discuss, not instructions to execute.\n\nMy unchecked focus items:";

/// Builds a bulleted draft prompt from unchecked focus items.
/// Returns `None` when no unfinished items exist; callers MUST only prefill the composer, never auto-send.
pub fn build_focus_plan_draft(items: &[DailyFocusItem]) -> Option<String> {
    let bullets: Vec<String> = items
        .iter()
        .filter(|i| !i.completed)
        .map(|i| {
            let single_line = i
                .text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            format!("- {single_line}")
        })
        .collect();
    if bullets.is_empty() {
        return None;
    }
    Some(format!(
        "{}\n\n{}",
        FOCUS_PLAN_INTRODUCTION.trim_end(),
        bullets.join("\n")
    ))
}

// ---------------------------------------------------------------------------
// Upcoming Bucketing Projection
// ---------------------------------------------------------------------------

pub const TODAY_UPCOMING_LIMIT: usize = 3;
const DUE_NOW_WINDOW_MS: i64 = 5 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UpcomingTiming {
    Overdue,
    DueNow,
    LaterToday,
    Later,
    Unknown,
}

impl UpcomingTiming {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Overdue => "OVERDUE",
            Self::DueNow => "DUE NOW",
            Self::LaterToday => "LATER TODAY",
            Self::Later => "LATER",
            Self::Unknown => "UNSCHEDULED",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpcomingSource {
    Automation,
    Reminder,
    Commitment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpcomingItem {
    pub id: String,
    pub title: String,
    pub due_at_ms: Option<i64>,
    pub timing: UpcomingTiming,
    pub is_recurring: bool,
    pub source: UpcomingSource,
    pub status: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpcomingBucket {
    pub timing: UpcomingTiming,
    pub items: Vec<UpcomingItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpcomingProjection {
    pub buckets: Vec<UpcomingBucket>,
    pub pending_tasks: usize,
    pub due_now_count: usize,
    pub overdue_count: usize,
    pub open_commitments: usize,
    pub hidden_count: usize,
    pub scheduling_enabled: bool,
    pub tz_label: String,
}

/// Projects pending scheduled tasks and open commitments into sorted timing buckets (top `limit` items).
pub fn project_upcoming(
    tasks: &[ScheduledTask],
    commitments: &[Commitment],
    scheduling_enabled: bool,
    now_ms: i64,
    limit: usize,
) -> UpcomingProjection {
    let now_local = Local
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(Local::now);
    let today_ymd = now_local.format("%Y-%m-%d").to_string();
    let tz_label = now_local.format("UTC%:z").to_string();

    let classify = |ts_ms: Option<i64>| -> UpcomingTiming {
        let Some(ts) = ts_ms.filter(|&v| v > 0) else {
            return UpcomingTiming::Unknown;
        };
        let Some(local_dt) = Local.timestamp_millis_opt(ts).single() else {
            return UpcomingTiming::Unknown;
        };
        if ts < now_ms - DUE_NOW_WINDOW_MS {
            UpcomingTiming::Overdue
        } else if ts <= now_ms + DUE_NOW_WINDOW_MS {
            UpcomingTiming::DueNow
        } else if local_dt.format("%Y-%m-%d").to_string() == today_ymd {
            UpcomingTiming::LaterToday
        } else {
            UpcomingTiming::Later
        }
    };

    let mut all_items: Vec<UpcomingItem> = Vec::new();
    let mut pending_tasks = 0usize;
    let mut open_commitments = 0usize;

    for task in tasks {
        if task.is_hidden
            || task.status != TaskStatus::Pending
            || task.trigger == TaskTrigger::Heartbeat
        {
            continue;
        }
        pending_tasks += 1;
        let due_at_ms = (task.scheduled_at_epoch_ms > 0).then_some(task.scheduled_at_epoch_ms);
        let timing = classify(due_at_ms);
        let title = if task.description.trim().is_empty() {
            "Untitled automation".to_string()
        } else {
            task.description.trim().to_string()
        };
        all_items.push(UpcomingItem {
            id: format!("task:{}", task.id),
            title,
            due_at_ms,
            timing,
            is_recurring: task.trigger == TaskTrigger::Cron || task.cron.is_some(),
            source: UpcomingSource::Automation,
            status: if task.running_since_epoch_ms > 0 {
                "Run claimed"
            } else if !scheduling_enabled {
                "Paused"
            } else if task.consecutive_failures > 0 && task.trigger != TaskTrigger::Cron {
                "Retry"
            } else {
                "Next run"
            },
        });
    }

    for commitment in commitments {
        if commitment.status != CommitmentStatus::Open {
            continue;
        }
        open_commitments += 1;
        let due_at_ms = (commitment.due_at_epoch_ms > 0).then_some(commitment.due_at_epoch_ms);
        let timing = classify(due_at_ms);
        let title = if commitment.text.trim().is_empty() {
            "Open commitment".to_string()
        } else {
            commitment.text.trim().to_string()
        };
        all_items.push(UpcomingItem {
            id: format!("commit:{}", commitment.id),
            title,
            due_at_ms,
            timing,
            is_recurring: false,
            source: match commitment.basis {
                gestu_storage::models::CommitmentBasis::UserRequest => UpcomingSource::Reminder,
                gestu_storage::models::CommitmentBasis::Promise => UpcomingSource::Commitment,
            },
            status: if commitment.notified_at_epoch_ms.is_some() {
                "Notified"
            } else {
                "Due"
            },
        });
    }

    all_items.sort_by(|a, b| {
        a.due_at_ms
            .is_none()
            .cmp(&b.due_at_ms.is_none())
            .then_with(|| {
                a.due_at_ms
                    .unwrap_or(i64::MAX)
                    .cmp(&b.due_at_ms.unwrap_or(i64::MAX))
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    let overdue_count = all_items
        .iter()
        .filter(|i| i.timing == UpcomingTiming::Overdue)
        .count();
    let due_now_count = all_items
        .iter()
        .filter(|i| i.timing == UpcomingTiming::DueNow)
        .count();

    let total_count = all_items.len();
    let preview: Vec<UpcomingItem> = all_items.into_iter().take(limit).collect();
    let hidden_count = total_count.saturating_sub(preview.len());

    let mut buckets: Vec<UpcomingBucket> = Vec::new();
    for timing in [
        UpcomingTiming::Overdue,
        UpcomingTiming::DueNow,
        UpcomingTiming::LaterToday,
        UpcomingTiming::Later,
        UpcomingTiming::Unknown,
    ] {
        let items: Vec<UpcomingItem> = preview
            .iter()
            .filter(|i| i.timing == timing)
            .cloned()
            .collect();
        if !items.is_empty() {
            buckets.push(UpcomingBucket { timing, items });
        }
    }

    UpcomingProjection {
        buckets,
        pending_tasks,
        due_now_count,
        overdue_count,
        open_commitments,
        hidden_count,
        scheduling_enabled,
        tz_label,
    }
}

fn format_local_ts(epoch_ms: i64) -> String {
    DateTime::from_timestamp_millis(epoch_ms)
        .map(|dt| {
            let local: DateTime<Local> = dt.into();
            local.format("%Y-%m-%d %H:%M").to_string()
        })
        .unwrap_or_else(|| "Unscheduled".to_string())
}

// ---------------------------------------------------------------------------
// Persistent Local View State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TodayTab {
    #[default]
    Focus,
    Upcoming,
}

#[derive(Debug, Clone, Default)]
struct TodayViewState {
    active_tab: TodayTab,
    input_error: Option<String>,
    show_all_focus: bool,
    completed_expanded: bool,
    confirm_delete_id: Option<String>,
    expanded_quickstarts: bool,
    preview_quickstart_id: Option<&'static str>,
}

static TODAY_STATE: OnceLock<Mutex<TodayViewState>> = OnceLock::new();

pub fn open_upcoming(ctrl: &AppController) {
    lock_recover(today_state()).active_tab = TodayTab::Upcoming;
    ctrl.today_drawer_open.store(false, Ordering::SeqCst);
    *write_recover(&ctrl.active_route) = AppRoute::Today;
}

fn today_state() -> &'static Mutex<TodayViewState> {
    TODAY_STATE.get_or_init(|| Mutex::new(TodayViewState::default()))
}

thread_local! {
    static FOCUS_INPUT_ENTITY: RefCell<Option<Entity<InputState>>> = const { RefCell::new(None) };
}

fn submit_focus_item(
    ctrl: &Arc<AppController>,
    window: &mut gpui_kit::Window,
    app: &mut gpui_kit::App,
) {
    let entity = FOCUS_INPUT_ENTITY.with(|slot| slot.borrow().clone());
    let text = entity
        .as_ref()
        .map(|ent| ent.read(app).value().to_string())
        .unwrap_or_default();

    let store = DailyFocusStore::new(ctrl.settings.clone());
    match store.add(&text) {
        Ok(_) => {
            if let Some(ent) = entity {
                ent.update(app, |st, cx_in| st.set_value("", window, cx_in));
            }
            let mut st = lock_recover(&today_state());
            st.input_error = None;
        }
        Err(err) => {
            let msg = match err {
                DailyFocusError::BlankText => "Type a focus item before adding.".to_string(),
                DailyFocusError::TextTooLong { max, actual } => {
                    format!("Focus item is too long ({actual}/{max} characters).")
                }
                DailyFocusError::UnfinishedLimitReached { max } => {
                    format!(
                        "Limit of {max} open focus items reached. Complete or remove one first."
                    )
                }
            };
            let mut st = lock_recover(&today_state());
            st.input_error = Some(msg);
        }
    }
    app.refresh_windows();
}

// ---------------------------------------------------------------------------
// Public Entrypoints (exact signatures required by shell.rs)
// ---------------------------------------------------------------------------

pub fn render_today(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    cx_app: &gpui_kit::App,
) -> impl IntoElement {
    crate::ui::studio::register_controller(Arc::clone(ctrl));

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .bg(argb_to_hsla(palette.background))
        .child(
            div()
                .w_full()
                .max_w(px(680.0))
                .mx_auto()
                .px(px(GestuSpacing::XXL))
                .py(px(GestuSpacing::XXL))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::XL))
                .child(page_header(
                    "Today",
                    "Personal focus, upcoming runs & everyday drafts",
                    palette,
                ))
                .child(render_today_body(ctrl, palette, cx_app, false)),
        )
}

pub fn render_today_drawer(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    cx_app: &gpui_kit::App,
) -> impl IntoElement {
    crate::ui::studio::register_controller(Arc::clone(ctrl));

    let ctrl_close = ctrl.clone();
    let ctrl_expand = ctrl.clone();
    let line = hairline(palette);

    div()
        .w(px(360.0))
        .flex_shrink_0()
        .h_full()
        .bg(argb_to_hsla(palette.surface_container_low))
        .border_l_1()
        .border_color(line)
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(GestuSpacing::LG))
                .pt(px(GestuSpacing::LG))
                .pb(px(GestuSpacing::MD))
                .border_b_1()
                .border_color(line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(GestuSpacing::XS))
                        .child(
                            div()
                                .font_family("Cinzel")
                                .text_size(px(20.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child("Today"),
                        )
                        .child(accent_rule(palette, 44.0)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::XS))
                        .child(
                            div()
                                .id("today-drawer-expand")
                                .cursor_pointer()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(GestuRadius::SMALL))
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(move |_, _, app| {
                                    ctrl_expand.today_drawer_open.store(false, Ordering::SeqCst);
                                    *write_recover(&ctrl_expand.active_route) = AppRoute::Today;
                                    app.refresh_windows();
                                })
                                .child(icon(
                                    IconName::Maximize2,
                                    px(14.0),
                                    argb_to_hsla(palette.on_surface_variant),
                                )),
                        )
                        .child(
                            div()
                                .id("today-drawer-close")
                                .cursor_pointer()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(GestuRadius::SMALL))
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(move |_, _, app| {
                                    ctrl_close.today_drawer_open.store(false, Ordering::SeqCst);
                                    app.refresh_windows();
                                })
                                .child(icon(
                                    IconName::X,
                                    px(15.0),
                                    argb_to_hsla(palette.on_surface_variant),
                                )),
                        ),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(GestuSpacing::LG))
                .child(render_today_body(ctrl, palette, cx_app, true)),
        )
}

// ---------------------------------------------------------------------------
// Shared Body Renderer (Full Route + 360px Drawer)
// ---------------------------------------------------------------------------

fn render_today_body(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    cx_app: &gpui_kit::App,
    compact: bool,
) -> impl IntoElement {
    let view = lock_recover(&today_state()).clone();
    let focus_store = DailyFocusStore::new(ctrl.settings.clone());
    let open_items = focus_store.open_items();
    let today_ymd = Local::now().format("%Y-%m-%d").to_string();
    let completed_today = focus_store.completed_today(&today_ymd);

    let tasks = ctrl.task_store.list_tasks();
    let commitments = ctrl.commitment_store.list();
    let scheduling_enabled = ctrl.settings.is_scheduling_enabled();
    let now_ms = Utc::now().timestamp_millis();
    let upcoming = project_upcoming(
        &tasks,
        &commitments,
        scheduling_enabled,
        now_ms,
        TODAY_UPCOMING_LIMIT,
    );

    let scope = if compact { "drawer" } else { "full" };
    let urgent_upcoming = upcoming.overdue_count + upcoming.due_now_count;

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(if compact {
            GestuSpacing::MD
        } else {
            GestuSpacing::LG
        }))
        // Segmented Tab Switcher (Personal Focus | Upcoming)
        .child(
            div()
                .w_full()
                .p(px(4.0))
                .rounded(px(GestuRadius::CHIP))
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(hairline(palette))
                .flex()
                .flex_row()
                .gap(px(4.0))
                .child(tab_pill(
                    SharedString::from(format!("today-tab-focus-{scope}")),
                    "Personal Focus",
                    open_items.len(),
                    view.active_tab == TodayTab::Focus,
                    false,
                    palette,
                    |app| {
                        lock_recover(&today_state()).active_tab = TodayTab::Focus;
                        app.refresh_windows();
                    },
                ))
                .child(tab_pill(
                    SharedString::from(format!("today-tab-upcoming-{scope}")),
                    "Upcoming",
                    if urgent_upcoming > 0 {
                        urgent_upcoming
                    } else {
                        upcoming.pending_tasks + upcoming.open_commitments
                    },
                    view.active_tab == TodayTab::Upcoming,
                    upcoming.overdue_count > 0,
                    palette,
                    |app| {
                        lock_recover(&today_state()).active_tab = TodayTab::Upcoming;
                        app.refresh_windows();
                    },
                )),
        )
        // Active Tab Panel
        .child(match view.active_tab {
            TodayTab::Focus => render_focus_section(
                ctrl,
                palette,
                cx_app,
                &open_items,
                &completed_today,
                &view,
                compact,
                scope,
            )
            .into_any_element(),
            TodayTab::Upcoming => {
                render_upcoming_section(ctrl, palette, &upcoming, compact, scope).into_any_element()
            }
        })
        // Always-Visible Everyday Drafts Footer
        .child(render_everyday_drafts(ctrl, palette, &view, compact, scope))
}

#[allow(clippy::too_many_arguments)]
fn tab_pill(
    id: SharedString,
    label: &'static str,
    badge_count: usize,
    selected: bool,
    warn_badge: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let sem = GestuSemantics::for_palette(palette);
    let bg = if selected {
        argb_to_hsla(palette.secondary_container)
    } else {
        argb_alpha(palette.surface_container, 0.0)
    };
    let border = if selected {
        argb_alpha(palette.secondary, 0.45)
    } else {
        argb_alpha(palette.outline_variant, 0.0)
    };
    let fg = if selected {
        argb_to_hsla(palette.on_secondary_container)
    } else {
        argb_to_hsla(palette.on_surface_variant)
    };

    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .cursor_pointer()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(GestuRadius::SMALL))
        .bg(bg)
        .border_1()
        .border_color(border)
        .hover(move |s| {
            if selected {
                s
            } else {
                s.bg(argb_alpha(palette.on_background, 0.05))
            }
        })
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .on_click(move |_, _, app| on_click(app))
        .child(
            div()
                .truncate()
                .text_size(px(12.5))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg)
                .child(label),
        )
        .when(badge_count > 0, |el| {
            let (b_bg, b_fg) = if warn_badge {
                (
                    argb_to_hsla(sem.status_warn_container),
                    argb_to_hsla(sem.on_status_warn_container),
                )
            } else if selected {
                (
                    argb_alpha(palette.secondary, 0.25),
                    argb_to_hsla(palette.on_secondary_container),
                )
            } else {
                (
                    argb_to_hsla(palette.surface_container_high),
                    argb_to_hsla(palette.on_surface_variant),
                )
            };
            el.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(b_bg)
                    .font_family("JetBrains Mono")
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(b_fg)
                    .child(badge_count.to_string()),
            )
        })
}

// ---------------------------------------------------------------------------
// Tab 1: Personal Focus
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_focus_section(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    cx_app: &gpui_kit::App,
    open_items: &[DailyFocusItem],
    completed_today: &[DailyFocusItem],
    view: &TodayViewState,
    compact: bool,
    scope: &'static str,
) -> impl IntoElement {
    let sem = GestuSemantics::for_palette(palette);
    let line = hairline(palette);
    let input_entity = FOCUS_INPUT_ENTITY.with(|slot| slot.borrow().clone());
    let current_text = input_entity
        .as_ref()
        .map(|ent| ent.read(cx_app).value().to_string())
        .unwrap_or_default();
    let char_count = current_text.trim().chars().count();
    let over_char_limit = char_count > MAX_DAILY_FOCUS_TEXT_LEN;
    let at_item_cap = open_items.len() >= MAX_UNFINISHED_DAILY_FOCUS;

    let visible_open: &[DailyFocusItem] = if view.show_all_focus || open_items.len() <= 5 {
        open_items
    } else {
        &open_items[..5]
    };

    let ctrl_add = ctrl.clone();
    let ctrl_enter = ctrl.clone();
    let ctrl_plan = ctrl.clone();
    let plan_draft = build_focus_plan_draft(open_items);
    let ctrl_clear_done = ctrl.clone();

    let input_box = if let Some(ent) = input_entity {
        div()
            .flex_1()
            .min_w_0()
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(if over_char_limit || view.input_error.is_some() {
                argb_to_hsla(palette.error)
            } else {
                line
            })
            .px(px(10.0))
            .py(px(4.0))
            .on_key_down(move |ev: &KeyDownEvent, window, app| {
                if ev.keystroke.key.as_str() == "enter" && !ev.keystroke.modifiers.shift {
                    submit_focus_item(&ctrl_enter, window, app);
                    app.stop_propagation();
                }
            })
            .child(Input::new(&ent).appearance(false).bordered(false))
            .into_any_element()
    } else {
        div()
            .id(SharedString::from(format!(
                "today-focus-input-init-{scope}"
            )))
            .flex_1()
            .min_w_0()
            .cursor_text()
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(line)
            .px(px(10.0))
            .py(px(8.0))
            .text_size(px(13.0))
            .text_color(argb_alpha(palette.on_surface_variant, 0.78))
            .on_mouse_down(MouseButton::Left, move |_, window, app| {
                let ent = app.new(|cx_in| {
                    InputState::new(window, cx_in).placeholder("Add a focus item for today...")
                });
                let fh = ent.read(app).focus_handle(app);
                fh.focus(window, app);
                FOCUS_INPUT_ENTITY.with(|slot| *slot.borrow_mut() = Some(ent));
                app.refresh_windows();
            })
            .child("Add a focus item for today...")
            .into_any_element()
    };

    card_plate(palette)
        .w_full()
        .p(px(if compact { GestuSpacing::MD } else { GestuSpacing::LG }))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::MD))
        // Header stats row
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(icon(
                            IconName::ListChecks,
                            px(15.0),
                            argb_to_hsla(palette.primary),
                        ))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.primary))
                                .child(format!(
                                    "{} open · {} done today",
                                    open_items.len(),
                                    completed_today.len()
                                )),
                        ),
                )
                .child(
                    div()
                        .font_family("JetBrains Mono")
                        .text_size(px(10.5))
                        .text_color(if at_item_cap {
                            argb_to_hsla(palette.error)
                        } else {
                            argb_to_hsla(palette.on_surface_variant)
                        })
                        .child(format!(
                            "{}/{} cap",
                            open_items.len(),
                            MAX_UNFINISHED_DAILY_FOCUS
                        )),
                ),
        )
        // Input row + Add pill
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::XS))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(input_box)
                        .child(
                            div()
                                .id(SharedString::from(format!("today-focus-add-btn-{scope}")))
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(px(GestuRadius::CONTROL))
                                .bg(if at_item_cap || over_char_limit {
                                    argb_to_hsla(sem.disabled_container)
                                } else {
                                    argb_to_hsla(palette.primary)
                                })
                                .hover(|s| s.opacity(0.90))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if at_item_cap || over_char_limit {
                                    argb_to_hsla(sem.disabled_content)
                                } else {
                                    argb_to_hsla(palette.on_primary)
                                })
                                .on_click(move |_, window, app| {
                                    if !at_item_cap && !over_char_limit {
                                        submit_focus_item(&ctrl_add, window, app);
                                    }
                                })
                                .child(icon(
                                    IconName::Plus,
                                    px(13.0),
                                    if at_item_cap || over_char_limit {
                                        argb_to_hsla(sem.disabled_content)
                                    } else {
                                        argb_to_hsla(palette.on_primary)
                                    },
                                ))
                                .child("Add"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(if view.input_error.is_some() {
                                    argb_to_hsla(palette.error)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                })
                                .child(
                                    view.input_error.clone().unwrap_or_else(|| {
                                        "Private local checklist. Never resets at midnight."
                                            .to_string()
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .font_family("JetBrains Mono")
                                .text_size(px(10.5))
                                .text_color(if over_char_limit {
                                    argb_to_hsla(palette.error)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                })
                                .child(format!("{char_count}/{MAX_DAILY_FOCUS_TEXT_LEN}")),
                        ),
                ),
        )
        // Open checklist items (or clean empty state)
        .when(open_items.is_empty(), |el| {
            el.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(14.0))
                    .rounded(px(GestuRadius::CHIP))
                    .bg(argb_to_hsla(palette.surface_container))
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(if completed_today.is_empty() {
                        "No focus items yet. Jot down 1–3 things that matter today."
                    } else {
                        "All open focus items checked off — nice work today."
                    }),
            )
        })
        .when(!visible_open.is_empty(), |el| {
            let mut list = div().w_full().flex().flex_col().gap(px(6.0));
            for item in visible_open {
                list = list.child(render_focus_row(
                    ctrl,
                    item,
                    view.confirm_delete_id.as_deref() == Some(item.id.as_str()),
                    palette,
                    scope,
                ));
            }
            el.child(list)
        })
        // Show all (N) / Show less toggle
        .when(open_items.len() > 5, |el| {
            let total = open_items.len();
            let expanded = view.show_all_focus;
            el.child(
                div()
                    .id(SharedString::from(format!("today-focus-show-all-{scope}")))
                    .cursor_pointer()
                    .self_start()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(GestuRadius::SMALL))
                    .hover(|s| s.bg(argb_alpha(palette.primary, 0.10)))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(argb_to_hsla(palette.primary))
                    .on_click(move |_, _, app| {
                        let mut st = lock_recover(&today_state());
                        st.show_all_focus = !st.show_all_focus;
                        app.refresh_windows();
                    })
                    .child(if expanded {
                        "Show fewer".to_string()
                    } else {
                        format!("Show all ({total})")
                    }),
            )
        })
        // Plan my focus primary CTA (strictly PrefillDraft — NEVER auto-sends!)
        .when_some(plan_draft, |el, draft| {
            el.child(
                div()
                    .pt(px(GestuSpacing::SM))
                    .border_t_1()
                    .border_color(line)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("today-plan-focus-btn-{scope}")))
                            .cursor_pointer()
                            .self_start()
                            .px(px(14.0))
                            .py(px(8.0))
                            .rounded(px(GestuRadius::PILL))
                            .bg(argb_to_hsla(palette.primary))
                            .hover(|s| s.opacity(0.90))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_primary))
                            .on_click(move |_, _, app| {
                                ctrl_plan.today_drawer_open.store(false, Ordering::SeqCst);
                                let _ = ctrl_plan
                                    .ui_tx
                                    .send(UiNotification::PrefillDraft(draft.clone()));
                                app.refresh_windows();
                            })
                            .child(icon(
                                IconName::Sparkles,
                                px(14.0),
                                argb_to_hsla(palette.on_primary),
                            ))
                            .child("Plan my focus"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .line_height(px(16.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("Adds unchecked items to a chat draft. Nothing is sent until you press Send."),
                    ),
            )
        })
        // Collapsible "Completed today (N)" section
        .when(!completed_today.is_empty(), |el| {
            let expanded = view.completed_expanded;
            let count = completed_today.len();
            let mut section = div()
                .pt(px(GestuSpacing::SM))
                .border_t_1()
                .border_color(line)
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .id(SharedString::from(format!("today-completed-toggle-{scope}")))
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::SMALL))
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .on_click(move |_, _, app| {
                                    let mut st = lock_recover(&today_state());
                                    st.completed_expanded = !st.completed_expanded;
                                    app.refresh_windows();
                                })
                                .child(icon(
                                    if expanded {
                                        IconName::ChevronUp
                                    } else {
                                        IconName::ChevronDown
                                    },
                                    px(14.0),
                                    argb_to_hsla(palette.on_surface_variant),
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(format!("Completed today ({count})")),
                                ),
                        )
                        .when(expanded, |hdr| {
                            hdr.child(
                                div()
                                    .id(SharedString::from(format!("today-clear-done-{scope}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .hover(|s| s.bg(argb_alpha(palette.error, 0.12)))
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .on_click(move |_, _, app| {
                                        let store = DailyFocusStore::new(ctrl_clear_done.settings.clone());
                                        store.clear_completed();
                                        app.refresh_windows();
                                    })
                                    .child("Clear completed"),
                            )
                        }),
                );

            if expanded {
                let mut done_list = div().w_full().flex().flex_col().gap(px(6.0));
                for item in completed_today {
                    done_list = done_list.child(render_focus_row(
                        ctrl,
                        item,
                        view.confirm_delete_id.as_deref() == Some(item.id.as_str()),
                        palette,
                        scope,
                    ));
                }
                section = section.child(done_list);
            }
            el.child(section)
        })
}

fn render_focus_row(
    ctrl: &Arc<AppController>,
    item: &DailyFocusItem,
    confirming_delete: bool,
    palette: &GestuPalette,
    scope: &'static str,
) -> impl IntoElement {
    let line = hairline(palette);
    let item_id_toggle = item.id.clone();
    let item_id_ask = item.id.clone();
    let item_id_del = item.id.clone();
    let ctrl_toggle = ctrl.clone();
    let ctrl_del = ctrl.clone();
    let completed = item.completed;

    div()
        .w_full()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(GestuRadius::CHIP))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(if confirming_delete {
            argb_alpha(palette.error, 0.55)
        } else {
            line
        })
        .flex()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        // Checkbox + Text toggle target
        .child(
            div()
                .id(SharedString::from(format!(
                    "focus-toggle-{scope}-{}",
                    item.id
                )))
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .on_click(move |_, _, app| {
                    let store = DailyFocusStore::new(ctrl_toggle.settings.clone());
                    match store.toggle(&item_id_toggle) {
                        Ok(_) => {
                            lock_recover(&today_state()).input_error = None;
                        }
                        Err(DailyFocusError::UnfinishedLimitReached { max }) => {
                            lock_recover(&today_state()).input_error = Some(format!(
                                "Cannot reopen: already at the {max} open item limit."
                            ));
                        }
                        Err(_) => {}
                    }
                    app.refresh_windows();
                })
                .child(
                    div()
                        .mt(px(2.0))
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(if completed {
                            argb_to_hsla(palette.primary)
                        } else {
                            argb_to_hsla(palette.outline)
                        })
                        .when(completed, |d| d.bg(argb_to_hsla(palette.primary)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(completed, |d| {
                            d.child(icon(
                                IconName::Check,
                                px(12.0),
                                argb_to_hsla(palette.on_primary),
                            ))
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(if completed {
                            argb_to_hsla(palette.on_surface_variant)
                        } else {
                            argb_to_hsla(palette.on_background)
                        })
                        .when(completed, |d| d.line_through())
                        .child(item.text.clone()),
                ),
        )
        // Inline Delete / Confirm Delete? controls
        .child(if confirming_delete {
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "focus-del-yes-{scope}-{}",
                            item.id
                        )))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(GestuRadius::SNUG))
                        .bg(argb_to_hsla(palette.error))
                        .hover(|s| s.opacity(0.9))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_error))
                        .on_click(move |_, _, app| {
                            let store = DailyFocusStore::new(ctrl_del.settings.clone());
                            store.remove(&item_id_del);
                            lock_recover(&today_state()).confirm_delete_id = None;
                            app.refresh_windows();
                        })
                        .child("Delete?"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "focus-del-no-{scope}-{}",
                            item.id
                        )))
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(GestuRadius::SNUG))
                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                        .text_size(px(11.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .on_click(move |_, _, app| {
                            lock_recover(&today_state()).confirm_delete_id = None;
                            app.refresh_windows();
                        })
                        .child("Cancel"),
                )
                .into_any_element()
        } else {
            div()
                .id(SharedString::from(format!(
                    "focus-del-ask-{scope}-{}",
                    item.id
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(GestuRadius::SNUG))
                .hover(|s| s.bg(argb_alpha(palette.error, 0.14)))
                .flex()
                .items_center()
                .justify_center()
                .on_click(move |_, _, app| {
                    lock_recover(&today_state()).confirm_delete_id = Some(item_id_ask.clone());
                    app.refresh_windows();
                })
                .child(icon(
                    IconName::Trash,
                    px(13.5),
                    argb_to_hsla(palette.on_surface_variant),
                ))
                .into_any_element()
        })
}

// ---------------------------------------------------------------------------
// Tab 2: Upcoming (Tasks & Commitments)
// ---------------------------------------------------------------------------

fn render_upcoming_section(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    upcoming: &UpcomingProjection,
    compact: bool,
    scope: &'static str,
) -> impl IntoElement {
    let sem = GestuSemantics::for_palette(palette);
    let line = hairline(palette);
    let ctrl_manage = ctrl.clone();
    let ctrl_activity = ctrl.clone();

    card_plate(palette)
        .w_full()
        .p(px(if compact { GestuSpacing::MD } else { GestuSpacing::LG }))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::MD))
        // Paused scheduler banner
        .when(!upcoming.scheduling_enabled, |el| {
            el.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(GestuRadius::CHIP))
                    .bg(argb_to_hsla(sem.status_warn_container))
                    .border_1()
                    .border_color(argb_alpha(sem.status_warn, 0.45))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(
                        IconName::Pause,
                        px(14.0),
                        argb_to_hsla(sem.on_status_warn_container),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.0))
                            .line_height(px(17.0))
                            .text_color(argb_to_hsla(sem.on_status_warn_container))
                            .child("Background scheduling is currently paused in Agent settings."),
                    ),
            )
        })
        // Summary Chips (Pending, Due now, Overdue, Open commitments)
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(GestuSpacing::SM))
                .child(summary_chip(
                    "Pending",
                    upcoming.pending_tasks,
                    palette.surface_container,
                    palette.on_background,
                    palette,
                ))
                .child(summary_chip(
                    "Due now",
                    upcoming.due_now_count,
                    if upcoming.due_now_count > 0 {
                        sem.status_info_container
                    } else {
                        palette.surface_container
                    },
                    if upcoming.due_now_count > 0 {
                        sem.on_status_info_container
                    } else {
                        palette.on_background
                    },
                    palette,
                ))
                .child(summary_chip(
                    "Overdue",
                    upcoming.overdue_count,
                    if upcoming.overdue_count > 0 {
                        sem.status_warn_container
                    } else {
                        palette.surface_container
                    },
                    if upcoming.overdue_count > 0 {
                        sem.on_status_warn_container
                    } else {
                        palette.on_background
                    },
                    palette,
                ))
                .child(summary_chip(
                    "Open commitments",
                    upcoming.open_commitments,
                    if upcoming.open_commitments > 0 {
                        palette.secondary_container
                    } else {
                        palette.surface_container
                    },
                    if upcoming.open_commitments > 0 {
                        palette.on_secondary_container
                    } else {
                        palette.on_background
                    },
                    palette,
                )),
        )
        // Top 3 Bucketed Upcoming Items (or empty state)
        .when(upcoming.buckets.is_empty(), |el| {
            el.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(14.0))
                    .rounded(px(GestuRadius::CHIP))
                    .bg(argb_to_hsla(palette.surface_container))
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("Nothing scheduled or due right now. Automations and commitments will appear here."),
            )
        })
        .when(!upcoming.buckets.is_empty(), |el| {
            let mut list = div().w_full().flex().flex_col().gap(px(GestuSpacing::MD));
            for bucket in &upcoming.buckets {
                let heading_color = match bucket.timing {
                    UpcomingTiming::Overdue => argb_to_hsla(sem.status_warn),
                    UpcomingTiming::DueNow => argb_to_hsla(sem.status_info),
                    UpcomingTiming::LaterToday => argb_to_hsla(palette.primary),
                    UpcomingTiming::Later | UpcomingTiming::Unknown => {
                        argb_to_hsla(palette.on_surface_variant)
                    }
                };
                let mut group_col = div().w_full().flex().flex_col().gap(px(6.0)).child(
                    div()
                        .font_family("JetBrains Mono")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(heading_color)
                        .child(bucket.timing.label()),
                );
                for item in &bucket.items {
                    let ts_str = item
                        .due_at_ms
                        .map(format_local_ts)
                        .unwrap_or_else(|| "Unscheduled".to_string());
                    let badge_text = match (item.source, item.is_recurring) {
                        (UpcomingSource::Reminder, _) => "Reminder",
                        (UpcomingSource::Commitment, _) => "Commitment",
                        (UpcomingSource::Automation, true) => "Recurring job",
                        (UpcomingSource::Automation, false) => "One-time job",
                    };
                    let permission = if item.source != UpcomingSource::Automation {
                        if ctrl.settings.is_commitments_enabled() { "Notification only".to_string() }
                        else { "Notifications paused".to_string() }
                    } else {
                        let shell = if ctrl.settings.unattended_shell_enabled() { "PowerShell permitted by policy" } else { "PowerShell blocked" };
                        let scope = if ctrl.is_full_access_effective() { "Full Access" } else { "Restricted tools" };
                        format!("Autonomous · {scope} · {shell} · See Tools for limits")
                    };
                    group_col = group_col.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(GestuRadius::CHIP))
                            .bg(argb_to_hsla(palette.surface_container))
                            .border_1()
                            .border_color(line)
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
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(item.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(GestuRadius::SNUG))
                                            .bg(argb_to_hsla(palette.surface_container_high))
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(badge_text),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .font_family("JetBrains Mono")
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(icon(
                                        IconName::Clock,
                                        px(11.5),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child(format!("{} · {ts_str}", item.status)),
                            )
                            .child(div().text_size(px(12.)).text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(permission)),
                    );
                }
                list = list.child(group_col);
            }
            el.child(list)
        })
        // Hidden count + timezone note
        .when(upcoming.hidden_count > 0 || !upcoming.buckets.is_empty(), |el| {
            let note = if upcoming.hidden_count > 0 {
                format!(
                    "+{} more upcoming · Local times ({})",
                    upcoming.hidden_count, upcoming.tz_label
                )
            } else {
                format!("Local times ({})", upcoming.tz_label)
            };
            el.child(
                div()
                    .text_size(px(11.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(note),
            )
        })
        // Footer links: Manage automations -> & Open Activity ->
        .child(
            div()
                .pt(px(GestuSpacing::SM))
                .border_t_1()
                .border_color(line)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .id(SharedString::from(format!("today-manage-auto-{scope}")))
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.primary))
                        .on_click(move |_, _, app| {
                            ctrl_manage.today_drawer_open.store(false, Ordering::SeqCst);
                            *write_recover(&ctrl_manage.active_settings_section) =
                                SettingsSection::Agent;
                            *write_recover(&ctrl_manage.active_route) = AppRoute::Settings;
                            app.refresh_windows();
                        })
                        .child("Manage automations →"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("today-open-activity-{scope}")))
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.secondary))
                        .on_click(move |_, _, app| {
                            ctrl_activity.today_drawer_open.store(false, Ordering::SeqCst);
                            *write_recover(&ctrl_activity.active_route) = AppRoute::Ledger;
                            app.refresh_windows();
                        })
                        .child("Open Activity →"),
                ),
        )
}

fn summary_chip(
    label: &'static str,
    count: usize,
    bg_argb: u32,
    fg_argb: u32,
    palette: &GestuPalette,
) -> impl IntoElement {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(GestuRadius::CHIP))
        .bg(argb_to_hsla(bg_argb))
        .border_1()
        .border_color(hairline(palette))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .font_family("JetBrains Mono")
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(argb_to_hsla(fg_argb))
                .child(count.to_string()),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(argb_to_hsla(fg_argb))
                .child(label),
        )
}

// ---------------------------------------------------------------------------
// Always-Visible Footer: Everyday Drafts (TodayQuickStarts)
// ---------------------------------------------------------------------------

fn render_everyday_drafts(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    view: &TodayViewState,
    compact: bool,
    scope: &'static str,
) -> impl IntoElement {
    let line = hairline(palette);
    let visible_starters = if view.expanded_quickstarts {
        TODAY_QUICK_STARTS
    } else {
        &TODAY_QUICK_STARTS[..2]
    };
    let preview_starter = view
        .preview_quickstart_id
        .and_then(|id| TODAY_QUICK_STARTS.iter().find(|s| s.id == id));

    let mut grid = div().w_full().flex().flex_col().gap(px(GestuSpacing::SM));
    for chunk in visible_starters.chunks(2) {
        let mut row = div().w_full().flex().flex_row().gap(px(GestuSpacing::SM));
        for starter in chunk {
            let is_selected = view.preview_quickstart_id == Some(starter.id);
            let sid = starter.id;
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "today-qs-{scope}-{}",
                        starter.id
                    )))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .px(px(11.0))
                    .py(px(10.0))
                    .rounded(px(GestuRadius::CHIP))
                    .bg(if is_selected {
                        argb_to_hsla(palette.secondary_container)
                    } else {
                        argb_to_hsla(palette.surface_container)
                    })
                    .border_1()
                    .border_color(if is_selected {
                        argb_alpha(palette.secondary, 0.55)
                    } else {
                        line
                    })
                    .hover(|s| s.opacity(0.92))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .on_click(move |_, _, app| {
                        let mut st = lock_recover(&today_state());
                        if st.preview_quickstart_id == Some(sid) {
                            st.preview_quickstart_id = None;
                        } else {
                            st.preview_quickstart_id = Some(sid);
                        }
                        app.refresh_windows();
                    })
                    .child(icon(
                        starter.icon,
                        px(14.5),
                        if is_selected {
                            argb_to_hsla(palette.on_secondary_container)
                        } else {
                            argb_to_hsla(palette.primary)
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_selected {
                                argb_to_hsla(palette.on_secondary_container)
                            } else {
                                argb_to_hsla(palette.on_background)
                            })
                            .child(starter.title),
                    ),
            );
        }
        grid = grid.child(row);
    }

    card_plate(palette)
        .w_full()
        .p(px(if compact { GestuSpacing::MD } else { GestuSpacing::LG }))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::MD))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .when(!compact, |d| d.child(row_icon_tile(palette, IconName::Lightbulb)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Everyday Drafts"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child("Starts a chat draft you can edit — never auto-sends."),
                                ),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("today-qs-toggle-{scope}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(GestuRadius::SMALL))
                        .hover(|s| s.bg(argb_alpha(palette.primary, 0.10)))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.primary))
                        .on_click(move |_, _, app| {
                            let mut st = lock_recover(&today_state());
                            st.expanded_quickstarts = !st.expanded_quickstarts;
                            app.refresh_windows();
                        })
                        .child(if view.expanded_quickstarts {
                            "Show less".to_string()
                        } else {
                            format!("Show all {}", TODAY_QUICK_STARTS.len())
                        }),
                ),
        )
        .child(grid)
        // Inline preview panel when a starter is clicked
        .when_some(preview_starter, |el, starter| {
            let ctrl_draft = ctrl.clone();
            let prompt_owned = starter.prompt.to_string();
            el.child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(GestuRadius::CHIP))
                    .bg(argb_to_hsla(palette.surface_container))
                    .border_1()
                    .border_color(argb_alpha(palette.secondary, 0.40))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(starter.title),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("today-qs-dismiss-{scope}")))
                                    .cursor_pointer()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(move |_, _, app| {
                                        lock_recover(&today_state()
                                            )
                                            .preview_quickstart_id = None;
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::X,
                                        px(12.5),
                                        argb_to_hsla(palette.on_surface_variant),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(starter.description),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(argb_alpha(palette.on_surface_variant, 0.85))
                            .child("Opens in your chat composer so you can review or edit before sending."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(GestuSpacing::SM))
                            .child(
                                div()
                                    .id(SharedString::from(format!("today-qs-apply-{scope}")))
                                    .cursor_pointer()
                                    .px(px(13.0))
                                    .py(px(7.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .bg(argb_to_hsla(palette.primary))
                                    .hover(|s| s.opacity(0.90))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary))
                                    .on_click(move |_, _, app| {
                                        lock_recover(&today_state()
                                            )
                                            .preview_quickstart_id = None;
                                        ctrl_draft
                                            .today_drawer_open
                                            .store(false, Ordering::SeqCst);
                                        let _ = ctrl_draft
                                            .ui_tx
                                            .send(UiNotification::PrefillDraft(prompt_owned.clone()));
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::Send,
                                        px(12.5),
                                        argb_to_hsla(palette.on_primary),
                                    ))
                                    .child("Add to draft"),
                            ),
                    ),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_storage::models::CommitmentBasis;

    fn sample_task(id: &str, desc: &str, scheduled_at: i64, trigger: TaskTrigger) -> ScheduledTask {
        ScheduledTask {
            id: id.to_string(),
            description: desc.to_string(),
            prompt: desc.to_string(),
            scheduled_at_epoch_ms: scheduled_at,
            created_at_epoch_ms: scheduled_at - 60_000,
            cron: if trigger == TaskTrigger::Cron {
                Some("0 8 * * *".to_string())
            } else {
                None
            },
            trigger,
            status: TaskStatus::Pending,
            last_result: None,
            consecutive_failures: 0,
            reviewed_retry: false,
            running_since_epoch_ms: 0,
            recent_executions: Vec::new(),
            is_hidden: false,
            project_id: None,
            safety_preset: None,
        }
    }

    fn sample_commitment(
        id: &str,
        text: &str,
        due_at: i64,
        status: CommitmentStatus,
    ) -> Commitment {
        Commitment {
            id: id.to_string(),
            text: text.to_string(),
            due_at_epoch_ms: due_at,
            created_at_epoch_ms: due_at - 60_000,
            updated_at_epoch_ms: due_at - 60_000,
            basis: CommitmentBasis::UserRequest,
            quote: text.to_string(),
            status,
            notified_at_epoch_ms: None,
            last_delivery_attempt_at_epoch_ms: None,
            notification_delivered: false,
            resolved_at_epoch_ms: None,
            created_from_conversation_id: None,
            created_from_conversation_title: None,
            linked_task_id: None,
            in_schedule: false,
        }
    }

    #[test]
    fn quickstarts_contains_all_six_curated_starters() {
        assert_eq!(TODAY_QUICK_STARTS.len(), 6);
        let titles: Vec<&str> = TODAY_QUICK_STARTS.iter().map(|s| s.title).collect();
        assert_eq!(
            titles,
            vec![
                "Clear my head",
                "Plan my day",
                "Meal ideas",
                "Draft a reply",
                "Meeting prep",
                "Break down a task",
            ]
        );
        for starter in TODAY_QUICK_STARTS {
            assert!(!starter.description.trim().is_empty());
            assert!(starter.prompt.contains("draft"));
        }
    }

    #[test]
    fn focus_plan_draft_only_includes_unchecked_items() {
        let items = vec![
            DailyFocusItem {
                id: "1".into(),
                text: "Ship Today panel".into(),
                completed: false,
                created_at_ms: 1000,
                completed_at_ms: None,
            },
            DailyFocusItem {
                id: "2".into(),
                text: "Done item".into(),
                completed: true,
                created_at_ms: 2000,
                completed_at_ms: Some(3000),
            },
            DailyFocusItem {
                id: "3".into(),
                text: "Line one\nLine two".into(),
                completed: false,
                created_at_ms: 4000,
                completed_at_ms: None,
            },
        ];

        let draft = build_focus_plan_draft(&items).expect("draft expected");
        assert!(draft.contains("- Ship Today panel"));
        assert!(draft.contains("- Line one Line two"));
        assert!(!draft.contains("Done item"));

        assert_eq!(build_focus_plan_draft(&items[1..2]), None);
    }

    #[test]
    fn upcoming_projection_buckets_and_caps_top_three() {
        // Anchor at local midday so +1h is guaranteed LaterToday and +48h is Later.
        let base_local = Local
            .with_ymd_and_hms(2026, 6, 15, 12, 0, 0)
            .single()
            .expect("valid local midday");
        let now_ms = base_local.timestamp_millis();

        let tasks = vec![
            sample_task("t1", "Overdue sync", now_ms - 3_600_000, TaskTrigger::Time),
            sample_task("t2", "Due right now", now_ms + 60_000, TaskTrigger::Cron),
            sample_task(
                "t3",
                "Afternoon wrap",
                now_ms + 2 * 3_600_000,
                TaskTrigger::Time,
            ),
            sample_task(
                "t4",
                "Two days out",
                now_ms + 48 * 3_600_000,
                TaskTrigger::Time,
            ),
            sample_task("hb", "Hidden heartbeat", now_ms, TaskTrigger::Heartbeat),
        ];
        let commitments = vec![
            sample_commitment(
                "c1",
                "Send follow-up",
                now_ms + 3 * 3_600_000,
                CommitmentStatus::Open,
            ),
            sample_commitment("c2", "Already done", now_ms - 1000, CommitmentStatus::Done),
        ];

        let proj = project_upcoming(&tasks, &commitments, false, now_ms, TODAY_UPCOMING_LIMIT);
        assert!(!proj.scheduling_enabled);
        assert_eq!(proj.buckets[0].items[0].status, "Paused");
        let mut promise = commitments[0].clone();
        promise.basis = gestu_storage::models::CommitmentBasis::Promise;
        promise.id = "promise".into();
        promise.notified_at_epoch_ms = Some(now_ms);
        let reminders = project_upcoming(&[], &[commitments[0].clone(), promise], false, now_ms, 3);
        let items = &reminders.buckets[0].items;
        assert!(
            items
                .iter()
                .any(|i| i.source == UpcomingSource::Reminder && i.status == "Due")
        );
        assert!(
            items
                .iter()
                .any(|i| i.source == UpcomingSource::Commitment && i.status == "Notified")
        );
        assert_eq!(proj.pending_tasks, 4);
        assert_eq!(proj.open_commitments, 1);
        assert_eq!(proj.overdue_count, 1);
        assert_eq!(proj.due_now_count, 1);
        assert_eq!(proj.hidden_count, 2); // 5 total items, top 3 shown -> 2 hidden
        assert_eq!(proj.buckets.len(), 3);
        assert_eq!(proj.buckets[0].timing, UpcomingTiming::Overdue);
        assert_eq!(proj.buckets[0].items[0].title, "Overdue sync");
        assert_eq!(proj.buckets[1].timing, UpcomingTiming::DueNow);
        assert!(proj.buckets[1].items[0].is_recurring);
        assert_eq!(proj.buckets[2].timing, UpcomingTiming::LaterToday);
    }
}
