//! Desktop Home. Summary data is local to this Windows profile.
use super::composer::ComposerMenu;
use super::tokens::GestuRadius;
use crate::icons::icon;
use crate::state::{AppController, AppRoute, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::turn_runtime::{lock_recover, read_recover, write_recover};
use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone};
use gestu_storage::models::{
    Attachment, CommitmentStatus, Conversation, RunKind, RunRecord, RunStatus, ScheduledTask,
    TaskStatus, TaskTrigger,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::TextareaState;
use gpui_kit::{
    App, Div, Entity, Focusable as _, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub const PLAN: &str = "Help me plan today. Ask for my top three priorities, then suggest a timed plan with breaks. Show the plan here and wait for my approval before changing anything.";
#[derive(Default)]
pub struct HomeState {
    pub expanded: AtomicBool,
    cache: Mutex<Option<Cache>>,
    connecting: Mutex<Option<Draft>>,
    user_turn: Mutex<Option<String>>,
}
impl HomeState {
    pub fn mark_user_turn(&self, id: &str) {
        *lock_recover(&self.user_turn) = Some(id.to_owned());
    }
    pub fn is_user_turn(&self, id: &str) -> bool {
        lock_recover(&self.user_turn).as_deref() == Some(id)
    }
    pub fn complete_user_turn(&self, id: &str) -> bool {
        let mut live = lock_recover(&self.user_turn);
        if live.as_deref() != Some(id) {
            return false;
        }
        *live = None;
        *lock_recover(&self.cache) = None;
        true
    }
}

struct Draft {
    text: String,
    attachments: Vec<Attachment>,
    chat: String,
    service: String,
}

/// Do not clear the composer, consume attachments or write a conversation row
/// until the first connection succeeds. The provisioning request contains no draft.
pub fn submit(
    ctrl: &Arc<AppController>,
    input: &Entity<TextareaState>,
    text: String,
    win: &mut Window,
    cx: &mut App,
) {
    let service = ctrl.settings.current_service_id();
    if !ctrl.is_streaming.load(Ordering::SeqCst)
        && let Some(issue) = ctrl.chat_setup_issue()
    {
        let _ = ctrl.ui_tx.send(UiNotification::StatusMessage(issue));
        ctrl.set_composer_menu(Some(ComposerMenu::Model));
        return;
    }
    if !ctrl.is_streaming.load(Ordering::SeqCst) && ctrl.free_cloud.is_managed_instance(&service) {
        if ctrl.free_cloud.is_total_privacy() {
            let _ = ctrl.ui_tx.send(UiNotification::StatusMessage(
                "Total Privacy is on. Choose a local model to send.".into(),
            ));
            return;
        }
        let now = Local::now().timestamp_millis();
        let mut connecting = lock_recover(&ctrl.home.connecting);
        if connecting.is_some() {
            return;
        }
        if ctrl.free_cloud.virtual_key(now).is_empty() {
            *connecting = Some(Draft {
                text,
                attachments: read_recover(&ctrl.pending_attachments).clone(),
                chat: read_recover(&ctrl.current_conversation_id).clone(),
                service,
            });
            let free = ctrl.free_cloud.clone();
            let tx = ctrl.ui_tx.clone();
            let _ = tx.send(UiNotification::StatusMessage(
                "Connecting to the Gestu Cloud trial…".into(),
            ));
            ctrl.runtime.spawn(async move {
                let outcome = free.ensure_free_token(false, now).await.map(|_| ());
                let _ = tx.send(UiNotification::FreeSetupFinished(outcome));
            });
            return;
        }
    }
    input.update(cx, |st, c| st.set_value("", win, c));
    ctrl.send_composer_message(text);
}

pub fn finish_setup(
    ctrl: &Arc<AppController>,
    input: &Entity<TextareaState>,
    result: &Result<(), String>,
    win: &mut Window,
    cx: &mut App,
) -> Option<String> {
    let draft = lock_recover(&ctrl.home.connecting).take()?;
    if let Err(message) = result {
        return Some(format!(
            "Cloud trial couldn't connect. {message} Your draft is still here."
        ));
    }
    if ctrl.free_cloud.is_total_privacy()
        || *read_recover(&ctrl.active_route) != AppRoute::Chat
        || ctrl.settings.current_service_id() != draft.service
        || *read_recover(&ctrl.current_conversation_id) != draft.chat
        || ctrl.is_streaming.load(Ordering::SeqCst)
        || input.read(cx).value().as_ref() != draft.text.as_str()
        || *read_recover(&ctrl.pending_attachments) != draft.attachments
    {
        return Some("Setup finished. Review your draft and send when ready.".into());
    }
    submit(ctrl, input, draft.text, win, cx);
    None
}
struct Cache {
    at: Instant,
    chats: Weak<Vec<Conversation>>,
    week: Week,
}
#[derive(Clone, Default)]
struct Week {
    days: [bool; 7],
    chats: usize,
    runs: usize,
    memories: usize,
    briefings: usize,
    next: Option<i64>,
    last: Option<i64>,
    upcoming: usize,
    resume: Option<(String, String)>,
    badge: usize,
    has_runs: bool,
}
fn local_date(ms: i64) -> Option<NaiveDate> {
    Some(Local.timestamp_millis_opt(ms).single()?.date_naive())
}
fn day_index(today: NaiveDate, now: i64, ms: i64) -> Option<usize> {
    if ms <= 0 || ms > now {
        return None;
    }
    let days = (today - local_date(ms)?).num_days();
    (0..7).contains(&days).then_some((6 - days) as usize)
}
fn summarize(
    now: i64,
    chats: &[Conversation],
    tasks: &[ScheduledTask],
    records: &[RunRecord],
    scheduling: bool,
) -> Week {
    let mut w = Week::default();
    let Some(today) = local_date(now) else {
        return w;
    };
    let mut latest = 0;
    for chat in chats
        .iter()
        .filter(|c| c.r#type == Conversation::TYPE_CHAT && !c.archived)
    {
        let mut asked = false;
        let mut answered = false;
        for m in &chat.messages {
            if m.role == "user" {
                asked = !m.content.trim().is_empty() || !m.attachments.is_empty();
            }
            if !asked
                || m.role != "assistant"
                || m.is_thinking
                || !m.tool_calls.is_empty()
                || m.content.trim().is_empty()
            {
                continue;
            }
            if let Some(day) = day_index(today, now, m.timestamp_epoch_ms) {
                w.days[day] = true;
                answered = true;
                if m.timestamp_epoch_ms > latest {
                    latest = m.timestamp_epoch_ms;
                    let title = if chat.title.trim().is_empty() {
                        "Untitled chat"
                    } else {
                        chat.title.trim()
                    };
                    w.resume = Some((
                        chat.id.clone(),
                        title
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(80)
                            .collect(),
                    ));
                }
            }
        }
        w.chats += usize::from(answered);
    }
    use std::collections::{HashMap, HashSet};
    let mut seen = HashSet::new();
    let mut ledger: HashMap<&str, Vec<&RunRecord>> = HashMap::new();
    for r in records {
        if r.kind == RunKind::Scheduled
            && seen.insert(&r.id)
            && let Some(id) = r.task_id.as_deref()
        {
            ledger.entry(id).or_default().push(r);
        }
    }
    let mut seen_tasks = HashSet::new();
    for t in tasks
        .iter()
        .filter(|t| !t.is_hidden && t.trigger != TaskTrigger::Heartbeat && seen_tasks.insert(&t.id))
    {
        if scheduling
            && t.status == TaskStatus::Pending
            && t.running_since_epoch_ms == 0
            && t.scheduled_at_epoch_ms >= now
        {
            w.upcoming += 1;
            w.next = Some(w.next.unwrap_or(i64::MAX).min(t.scheduled_at_epoch_ms));
        }
        let runs = ledger.get(t.id.as_str()).map_or(&[][..], Vec::as_slice);
        let mut observe = |ms, ok| {
            if let Some(day) = day_index(today, now, ms) {
                w.has_runs = true;
                if ok {
                    w.runs += 1;
                    w.days[day] = true;
                    w.last = Some(w.last.unwrap_or(0).max(ms));
                }
            }
        };
        for row in runs {
            observe(row.ended_at_epoch_ms, row.status == RunStatus::Ok);
        }
        let mut times = HashSet::new();
        for e in &t.recent_executions {
            let ms = e.timestamp_epoch_ms;
            if times.insert(ms)
                && !runs
                    .iter()
                    .any(|r| (r.started_at_epoch_ms..=r.ended_at_epoch_ms).contains(&ms))
            {
                observe(ms, e.success);
            }
        }
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn summary_counts_visible_replies_and_successes_once_in_local_week() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 12, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let mut chat = Conversation::new("a", "Plan", now);
        chat.messages = serde_json::from_value(json!([
            {"id":"1","role":"user","content":"Ask","timestampEpochMs":now-1000},
            {"id":"2","role":"assistant","content":"Answered","timestampEpochMs":now-500},
            {"id":"3","role":"assistant","content":"More","timestampEpochMs":now-80}
        ]))
        .unwrap();
        let mut unfinished = chat.clone();
        unfinished.messages.truncate(2);
        unfinished.messages[1].is_thinking = true;
        let mut old = chat.clone();
        old.archived = true;
        let task:ScheduledTask=serde_json::from_value(json!({"id":"t","prompt":"","description":"Test",
            "scheduledAtEpochMs":now+5000, "createdAtEpochMs":now-9000,
            "recentExecutions":[{"timestampEpochMs":now-20,"success":true},{"timestampEpochMs":now-700,"success":true},
                {"timestampEpochMs":now-600,"success":false}]})).unwrap();
        let run: RunRecord = serde_json::from_value(
            json!({"id":"r","taskId":"t","taskDescription":"Test","kind":"SCHEDULED",
            "startedAtEpochMs":now-40,"endedAtEpochMs":now-10,"status":"OK"}),
        )
        .unwrap();
        let mut hidden = task.clone();
        hidden.id = "hidden".into();
        hidden.is_hidden = true;
        let mut heartbeat = task.clone();
        heartbeat.id = "hb".into();
        heartbeat.trigger = TaskTrigger::Heartbeat;
        let w = summarize(
            now,
            &[chat, unfinished, old],
            &[task, hidden, heartbeat],
            &[run.clone(), run],
            true,
        );
        assert_eq!(w.chats, 1);
        assert_eq!(w.resume, Some(("a".into(), "Plan".into())));
        assert_eq!(w.runs, 2);
        assert_eq!(w.next, Some(now + 5000));
        assert_eq!(w.days, [false, false, false, false, false, false, true]);
        let today = local_date(now).unwrap();
        assert_eq!(day_index(today, now, now + 1), None);
        assert_eq!(day_index(today, now, now - 7 * 86400000), None);
        assert_eq!(day_index(today, now, now - 6 * 86400000), Some(0));
    }
}

fn week(ctrl: &AppController) -> Week {
    let chats = read_recover(&ctrl.saved_conversations).clone();
    let mut cache = lock_recover(&ctrl.home.cache);
    if let Some(c) = cache.as_ref()
        && c.at.elapsed() < Duration::from_secs(10)
        && c.chats.as_ptr() == Arc::as_ptr(&chats)
    {
        return c.week.clone();
    }
    let now = Local::now();
    let today = now.date_naive();
    let ms = now.timestamp_millis();
    let tasks = ctrl.task_store.list_tasks();
    let records = ctrl.run_ledger.records();
    let mut w = summarize(
        ms,
        &chats,
        &tasks,
        &records,
        ctrl.settings.is_scheduling_enabled(),
    );
    for m in ctrl.memory_store.get_all_memories() {
        if let Some(day) = day_index(today, ms, m.created_at) {
            w.days[day] = true;
            w.memories += 1;
        }
    }
    for i in 0..7 {
        let date = today - chrono::Days::new(6 - i as u64);
        let n = ctrl
            .settings
            .raw()
            .get_long(&format!("home.briefing.{date}"))
            .unwrap_or(0)
            .max(0) as usize;
        w.briefings = w.briefings.saturating_add(n);
        w.days[i] |= n > 0;
    }
    for reminder in ctrl
        .commitment_store
        .list()
        .into_iter()
        .filter(|m| m.status != CommitmentStatus::Cancelled)
    {
        if reminder.status == CommitmentStatus::Open {
            if reminder.due_at_epoch_ms >= ms {
                w.next = Some(w.next.unwrap_or(i64::MAX).min(reminder.due_at_epoch_ms));
            } else {
                w.badge += 1;
            }
        }
        if let Some(day) = day_index(today, ms, reminder.created_at_epoch_ms) {
            w.days[day] = true;
        }
    }
    w.badge += records
        .iter()
        .filter(|r| {
            matches!(r.status, RunStatus::Failed | RunStatus::Timeout)
                && day_index(today, ms, r.ended_at_epoch_ms).is_some()
        })
        .count();
    *cache = Some(Cache {
        at: Instant::now(),
        chats: Arc::downgrade(&chats),
        week: w.clone(),
    });
    w
}

pub fn add_draft(composer: &Entity<TextareaState>, text: &str, win: &mut Window, cx: &mut App) {
    let existing = composer.read(cx).value().to_string();
    let value = if existing.trim().is_empty() {
        text.to_owned()
    } else {
        format!("{existing}\n{text}")
    };
    composer.update(cx, |st, c| st.set_value(value, win, c));
    composer.read(cx).focus_handle(cx).focus(win, cx);
}

pub fn chip(
    id: &'static str,
    label: &'static str,
    glyph: IconName,
    primary: bool,
    p: &GestuPalette,
    action: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let color = if primary {
        p.on_primary
    } else {
        p.on_background
    };
    div()
        .id(id)
        .cursor_pointer()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .rounded(px(GestuRadius::PILL))
        .px(px(15.0))
        .py(px(9.0))
        .border_1()
        .border_color(if primary {
            argb_to_hsla(p.primary)
        } else {
            hairline(p)
        })
        .bg(argb_to_hsla(if primary {
            p.primary
        } else {
            p.surface_container_low
        }))
        .hover(|s| {
            s.bg(if primary {
                argb_alpha(p.primary, 0.86)
            } else {
                argb_to_hsla(p.surface_container_highest)
            })
        })
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(argb_to_hsla(color))
        .child(icon(
            glyph,
            px(16.0),
            argb_to_hsla(if primary { color } else { p.primary }),
        ))
        .child(label)
        .on_click(move |_, win, cx| {
            action(win, cx);
            cx.refresh_windows();
        })
}

fn stamp(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|t| {
            t.with_timezone(&Local)
                .format("%a %b %-d · %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// A new desktop profile is inert until its owner explicitly picks a service.
pub fn setup_choices(ctrl: &Arc<AppController>, p: &GestuPalette) -> Div {
    let private = ctrl.settings.total_privacy_mode();
    let mut panel = div()
        .w_full()
        .max_w(px(548.0))
        .pt(px(22.0))
        .flex()
        .flex_col()
        .gap(px(10.0));
    let choice = |id: &'static str,
                  glyph: IconName,
                  title: &'static str,
                  detail: String,
                  recommended: bool,
                  action: Box<dyn Fn() + 'static>| {
        let accent = argb_to_hsla(p.primary);
        let hover = argb_to_hsla(p.surface_container_highest);
        div()
            .id(id)
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(14.))
            .px(px(17.))
            .py(px(15.))
            .w_full()
            .rounded(px(17.))
            .border_1()
            .border_color(if recommended {
                argb_alpha(p.primary, 0.56)
            } else {
                hairline(p)
            })
            .bg(if recommended {
                argb_alpha(p.primary, 0.07)
            } else {
                argb_to_hsla(p.surface_container_low)
            })
            .hover(move |s| s.bg(hover))
            .child(
                div()
                    .size(px(38.))
                    .flex_shrink_0()
                    .rounded(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(argb_alpha(p.primary, 0.11))
                    .child(icon(glyph, px(19.), accent)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(9.))
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(p.on_background))
                            .child(title)
                            .when(recommended, |row| {
                                row.child(
                                    div()
                                        .rounded(px(10.))
                                        .px(px(8.))
                                        .py(px(2.))
                                        .bg(argb_alpha(p.primary, 0.14))
                                        .text_color(accent)
                                        .text_size(px(11.))
                                        .child("Recommended"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(argb_to_hsla(p.on_surface_variant))
                            .child(detail),
                    ),
            )
            .child(icon(IconName::ChevronRight, px(16.), accent))
            .on_click(move |_, _, cx| {
                action();
                cx.refresh_windows();
            })
    };
    let local = ctrl.clone();
    panel = panel.child(choice(
        "setup-local",
        IconName::Cpu,
        "Run AI on this PC",
        "Check memory, then download or import a model. No API key needed.".into(),
        true,
        Box::new(move || {
            let _ = local.ui_tx.send(UiNotification::OpenLocalModels);
        }),
    ));
    if private {
        return panel.child(
            div()
                .text_size(px(13.))
                .text_color(argb_to_hsla(p.on_surface_variant))
                .child("Total Privacy is on. Remote providers and the cloud trial are off."),
        );
    }
    let api = ctrl.clone();
    panel = panel.child(choice("setup-api", IconName::Key, "Use my API key",
        "Add a key and choose a model. Your provider receives your messages and chat context and bills you directly.".into(), false,
        Box::new(move || { let _ = api.ui_tx.send(UiNotification::AddApiProvider); })));
    let cloud = ctrl.clone();
    if let Ok(n @ 1..) = ctrl.free_cloud.trial_remaining() {
        let detail = if n == 1 {
            "1 reply left".into()
        } else {
            format!("{n} replies left")
        };
        panel = panel.child(choice("setup-cloud", IconName::Cloud, "Try Gestu Cloud",
            format!("One-time trial · {detail} · No monthly reset. Gestu Cloud receives your messages, relevant chat history, attachments and tool results."), false,
            Box::new(move || cloud.select_trial())));
    } else {
        panel = panel.child(
            div()
                .text_size(px(13.))
                .text_color(argb_to_hsla(p.on_surface_variant))
                .child(format!(
                    "{} · Continue with local AI, your API key or monthly Pro.",
                    ctrl.free_cloud.trial_label()
                )),
        );
    }
    let plans = ctrl.clone();
    panel.child(
        div()
            .id("setup-plans")
            .cursor_pointer()
            .flex()
            .justify_center()
            .py(px(8.))
            .text_size(px(13.))
            .text_color(argb_to_hsla(p.primary))
            .child("View plans or activate Pro")
            .on_click(move |_, _, cx| {
                let _ = plans.ui_tx.send(UiNotification::OpenPlans);
                cx.refresh_windows();
            }),
    )
}

pub fn content(
    ctrl: &Arc<AppController>,
    p: &GestuPalette,
    composer: &Entity<TextareaState>,
) -> Div {
    let w = week(ctrl);
    let c = ctrl.clone();
    let service = if ctrl.settings.total_privacy_mode() {
        "Total Privacy".to_string()
    } else if ctrl
        .free_cloud
        .is_managed_instance(&ctrl.settings.current_service_id())
    {
        if ctrl.voice_mode() {
            "Text sent to Gestu Cloud trial".into()
        } else {
            "Gestu Cloud trial · No monthly reset".into()
        }
    } else if ctrl.active_is_local() {
        "On this PC".into()
    } else {
        "Current provider".into()
    };
    let mut quick = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .justify_center()
        .items_center()
        .gap(px(9.0))
        .w_full();
    for (id, label, glyph, text) in [
        ("home-plan", "Plan my day", IconName::CalendarDays, PLAN),
        (
            "home-remember",
            "Remember",
            IconName::Bookmark,
            "Remember that ",
        ),
        ("home-remind", "Reminder", IconName::Clock, "Remind me to "),
    ] {
        let input = composer.clone();
        quick = quick.child(chip(
            id,
            label,
            glyph,
            id == "home-plan",
            p,
            move |win, cx| add_draft(&input, text, win, cx),
        ));
    }
    let mut shortcuts = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .w_full();
    for (id, label, glyph, tint, route) in [
        ("home-briefing", "Briefing", IconName::Sun, p.primary, None),
        (
            "home-studio",
            "Studio",
            IconName::Sparkles,
            p.secondary,
            Some(AppRoute::Studio),
        ),
        (
            "home-harness",
            "Build",
            IconName::Terminal,
            p.tertiary,
            Some(AppRoute::Harness),
        ),
        (
            "home-activity",
            "Activity",
            IconName::Activity,
            p.primary,
            Some(AppRoute::Ledger),
        ),
    ] {
        let ctrl = ctrl.clone();
        let input = composer.clone();
        shortcuts = shortcuts.child(
            div()
                .id(id)
                .cursor_pointer()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(7.0))
                .w(px(89.0))
                .py(px(7.0))
                .rounded(px(15.0))
                .hover(|s| s.bg(argb_to_hsla(p.surface_container)))
                .child(
                    div()
                        .relative()
                        .size(px(39.0))
                        .rounded(px(20.0))
                        .bg(argb_alpha(tint, 0.12))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(glyph, px(19.0), argb_to_hsla(tint)))
                        .when(id == "home-activity" && w.badge > 0, |e| {
                            e.child(
                                div()
                                    .absolute()
                                    .right(px(-5.))
                                    .top(px(-3.))
                                    .rounded(px(10.))
                                    .px(px(5.))
                                    .text_size(px(10.))
                                    .bg(argb_to_hsla(p.primary))
                                    .text_color(argb_to_hsla(p.on_primary))
                                    .child(w.badge.min(99).to_string()),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(p.on_background))
                        .child(label),
                )
                .on_click(move |_, win, cx| {
                    if let Some(route) = route {
                        *write_recover(&ctrl.active_route) = route;
                    } else {
                        add_draft(
                            &input,
                            "Give me a briefing on my focus, upcoming tasks and open commitments.",
                            win,
                            cx,
                        );
                        let k = format!("home.briefing.{}", Local::now().date_naive());
                        let s = ctrl.settings.raw();
                        s.put_long(&k, s.get_long(&k).unwrap_or(0).saturating_add(1));
                        *lock_recover(&ctrl.home.cache) = None;
                    }
                    cx.refresh_windows();
                }),
        );
    }
    let summary = week_card(ctrl, p, w, false);
    div()
        .w_full()
        .max_w(px(760.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(15.))
        .child(
            div()
                .id("home-change-service")
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(12.))
                .text_color(argb_to_hsla(p.on_surface_variant))
                .child(service)
                .child(
                    div()
                        .text_color(argb_to_hsla(p.primary))
                        .child("Change service"),
                )
                .child(icon(
                    IconName::ChevronDown,
                    px(12.),
                    argb_to_hsla(p.primary),
                ))
                .on_click(move |_, _, cx| {
                    c.set_composer_menu(Some(ComposerMenu::Model));
                    cx.refresh_windows();
                }),
        )
        .when(
            !ctrl.voice_mode() || ctrl.capture.waiting.load(Ordering::SeqCst),
            |el| el.child(quick).child(shortcuts).child(summary),
        )
}

fn week_card(ctrl: &Arc<AppController>, p: &GestuPalette, w: Week, open: bool) -> Div {
    let active = w.days.iter().filter(|day| **day).count();
    let today = Local::now().date_naive();
    let toggle = ctrl.clone();
    let mut summary = div()
        .w_full()
        .max_w(px(608.0))
        .flex()
        .flex_col()
        .rounded(px(18.0))
        .border_1()
        .border_color(hairline(p))
        .bg(argb_to_hsla(p.surface_container_low))
        .child(
            div()
                .id(if open { "week-heading" } else { "home-week" })
                .cursor_pointer()
                .rounded(px(17.0))
                .px(px(17.))
                .py(px(13.))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(12.))
                .hover(|s| s.bg(argb_to_hsla(p.surface_container)))
                .child(icon(
                    IconName::CalendarCheck,
                    px(18.),
                    argb_to_hsla(p.primary),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(156.))
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(p.on_background))
                                .child(
                                    w.next
                                        .filter(|_| !open)
                                        .map(|ms| format!("Up next · {}", stamp(ms)))
                                        .unwrap_or_else(|| "Your week with Gestu".into()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(argb_to_hsla(p.on_surface_variant))
                                .child(format!("Active on {active} of the last 7 days")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .children((0..7).map(|i| {
                            let date = today - chrono::Days::new(6 - i as u64);
                            let hit = w.days[i];
                            div()
                                .size(px(26.))
                                .rounded(px(8.))
                                .flex()
                                .justify_center()
                                .items_center()
                                .border_1()
                                .border_color(argb_alpha(p.primary, if i == 6 { 0.7 } else { 0.0 }))
                                .bg(argb_to_hsla(if hit {
                                    p.primary
                                } else {
                                    p.surface_container_high
                                }))
                                .text_color(argb_to_hsla(if hit {
                                    p.on_primary
                                } else {
                                    p.on_surface_variant
                                }))
                                .text_size(px(11.5))
                                .child(date.day().to_string())
                        })),
                )
                .child(icon(
                    if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    },
                    px(15.),
                    argb_to_hsla(p.on_surface_variant),
                ))
                .on_click(move |_, _, cx| {
                    toggle.home.expanded.fetch_xor(true, Ordering::Relaxed);
                    cx.refresh_windows();
                }),
        );
    if open {
        let mut detail = div()
            .flex()
            .flex_col()
            .px(px(18.))
            .pb(px(16.))
            .gap(px(12.))
            .text_size(px(12.5))
            .text_color(argb_to_hsla(p.on_surface_variant));
        for (label, value) in [
            ("Chats with replies", w.chats.to_string()),
            (
                "Successful scheduled runs",
                if w.has_runs {
                    w.runs.to_string()
                } else {
                    "—".into()
                },
            ),
            ("New memories", w.memories.to_string()),
            ("Briefings opened", w.briefings.to_string()),
            ("Upcoming tasks", w.upcoming.to_string()),
            (
                "Last completed",
                w.last.map(stamp).unwrap_or_else(|| "—".into()),
            ),
        ] {
            detail = detail.child(
                div().flex().justify_between().child(label).child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(p.on_background))
                        .child(value),
                ),
            );
        }
        let a = ctrl.clone();
        let b = ctrl.clone();
        let done = ctrl.clone();
        detail = detail.child(div().pt(px(5.)).text_size(px(11.5)).child("Includes today. A dash means there is no recorded history. Only records on this PC are counted."))
            .child(div().flex().flex_row().flex_wrap().gap(px(8.)).pt(px(7.))
            .child(chip("week-upcoming","Upcoming",IconName::Clock,false,p,move|_,_|{
                a.home.expanded.store(false, Ordering::Relaxed);
                crate::ui::today::open_upcoming(&a);
            }))
            .child(chip("week-ledger","Activity",IconName::Activity,false,p,move|_,_|{
                b.home.expanded.store(false, Ordering::Relaxed);
                *write_recover(&b.active_route)=AppRoute::Ledger;
            }))
            .child(div().flex_1())
            .child(chip("week-done","Done",IconName::Check,true,p,move|_,_|done.home.expanded.store(false, Ordering::Relaxed))));
        summary = summary.child(detail);
    }
    if let Some((id, title)) = w.resume {
        let ctrl = ctrl.clone();
        summary = summary.child(
            div()
                .id(if open { "week-resume" } else { "home-resume" })
                .cursor_pointer()
                .px(px(17.))
                .py(px(13.))
                .flex()
                .items_center()
                .gap(px(12.))
                .border_t_1()
                .border_color(hairline(p))
                .rounded_b(px(17.))
                .hover(|s| s.bg(argb_to_hsla(p.surface_container)))
                .child(icon(
                    IconName::MessageSquare,
                    px(18.),
                    argb_to_hsla(p.primary),
                ))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(p.on_background))
                        .child("Resume chat"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(p.on_surface_variant))
                        .child(title),
                )
                .child(icon(IconName::ArrowRight, px(15.), argb_to_hsla(p.primary)))
                .on_click(move |_, _, cx| {
                    ctrl.home.expanded.store(false, Ordering::Relaxed);
                    ctrl.select_conversation(&id);
                    cx.refresh_windows();
                }),
        );
    }

    summary
}

pub fn week_overlay(ctrl: &Arc<AppController>, p: &GestuPalette) -> impl IntoElement {
    let close = ctrl.clone();
    div()
        .id("week-overlay")
        .absolute()
        .inset_0()
        .occlude()
        .bg(argb_alpha(0xff000000, 0.54))
        .p(px(18.))
        .flex()
        .flex_col()
        .items_center()
        .overflow_y_scroll()
        .on_click(move |_, _, app| {
            close.home.expanded.store(false, Ordering::Relaxed);
            app.refresh_windows();
        })
        .child(div().flex_1())
        .child(
            week_card(ctrl, p, week(ctrl), true)
                .id("week-panel")
                .flex_shrink_0()
                .on_click(|_, _, app| app.stop_propagation()),
        )
        .child(div().flex_1())
}
