//! Opt-in actions from the last completed, user-initiated chat turn.
use super::{home, plan_time, today};
use crate::state::{AppController, UiNotification};
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::turn_runtime::read_recover;
use chrono::Local;
use gestu_storage::models::{ChatMessage, ChatRole, CommitmentBasis, MemoryCategory, MessagePart};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::{App, AppContext as _, Div, Entity, ParentElement, Styled, Window, div, px};
use regex::Regex;
use std::sync::{Arc, LazyLock, atomic::Ordering};

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Document,
    Preference(String),
    Calendar,
    CheckIn(String),
}
impl Action {
    fn key(&self) -> &'static str {
        match self {
            Self::Preference(_) => "home.hide.preference",
            Self::Document => "home.hide.document",
            Self::Calendar => "home.hide.calendar",
            Self::CheckIn(_) => "home.hide.checkin",
        }
    }
}

fn suggest(history: &[ChatMessage], i: usize) -> Option<Action> {
    let user = history.get(i)?;
    let answer = history.last()?;
    if user.role != ChatRole::User
        || user.ui_submission.is_some()
        || answer.role != ChatRole::Assistant
        || answer.is_thinking_only()
        || answer.text().trim().is_empty()
    {
        return None;
    }
    let mut longest = String::new();
    for part in &history[i + 1..] {
        if part.status_note
            || part.pending
            || part.ui_submission.is_some()
            || part.parts.iter().any(|p| match p {
                MessagePart::ToolCall { name, .. } => name != "update_notes",
                MessagePart::ToolResult { tool_name, .. } => {
                    tool_name.as_deref() != Some("update_notes")
                }
                _ => false,
            })
        {
            return None;
        }
        if part.role == ChatRole::Assistant && !part.is_thinking_only() {
            let text = part.text();
            if text.len() > longest.len() {
                longest = text;
            }
        }
    }
    let input = user.text();
    let text = input.trim();
    let length = longest.chars().take(180).count();
    if text == home::PLAN || (answer.text().trim_end().ends_with(['?', '？']) && length < 180) {
        return None;
    }
    if !user.attachments.is_empty() {
        return user
            .attachments
            .iter()
            .any(|a| a.mime_type == "application/pdf" || a.mime_type.starts_with("text/"))
            .then_some(Action::Document);
    }
    static PREF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(i prefer |please always |i like my |je préfère |je souhaite que |ich bevorzuge |prefiero |preferisco |prefiro |我喜欢|我希望|私は.+が好き|저는.+좋아)").unwrap()
    });
    static CALENDAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(calendar|calendrier|kalender|calendario|calendário)\b|日历|カレンダー|캘린더",
        )
        .unwrap()
    });
    static MEETING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(appointment|meeting|rendez-vous|termin|cita|appuntamento|reunião)\b|预约|会議|약속").unwrap()
    });
    static PLAN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(plan|schedule|priorities|planning|zeitplan|horario|programma|planejar)\b|计划|計画|계획").unwrap()
    });
    static NEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(tomorrow|demain|morgen|mañana|domani|amanhã)\b|明天|明日|내일").unwrap()
    });
    let intent = text.chars().take(512).collect::<String>().to_lowercase();
    if (6..=180).contains(&text.chars().take(181).count())
        && !text.chars().any(char::is_control)
        && PREF.is_match(&intent)
    {
        return Some(Action::Preference(text.to_string()));
    }
    if CALENDAR.is_match(&intent) {
        return Some(Action::Calendar);
    }
    let tomorrow = NEXT.is_match(&intent);
    let day_plan = history[..i]
        .iter()
        .rev()
        .find(|m| m.role == ChatRole::User)
        .is_some_and(|m| m.text() == home::PLAN);
    if MEETING.is_match(&intent)
        || (length >= 80 && (day_plan || tomorrow || PLAN.is_match(&intent)))
    {
        return Some(Action::CheckIn(plan_time::draft(
            &intent,
            &longest,
            tomorrow,
            user.timestamp_epoch_ms,
            Local::now(),
        )));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_storage::models::PersistedMessage;
    fn msg(role: &str, text: &str) -> ChatMessage {
        serde_json::from_value::<PersistedMessage>(
            serde_json::json!({"id":role,"role":role,"content":text}),
        )
        .unwrap()
        .to_chat_message()
    }
    #[test]
    fn only_the_users_words_can_become_a_preference() {
        let user = msg("user", "I prefer dark mode");
        let reply = msg("assistant", "I prefer light mode.");
        assert_eq!(
            suggest(&[user.clone(), reply.clone()], 0),
            Some(Action::Preference("I prefer dark mode".into()))
        );
        assert_eq!(suggest(&[msg("user", "Hi"), reply.clone()], 0), None);
        assert_eq!(
            suggest(&[user.clone(), msg("assistant", "Which one?")], 0),
            None
        );
        let mut status = reply.clone();
        status.status_note = true;
        assert_eq!(suggest(&[user.clone(), status, reply.clone()], 0), None);
        let mut file = user;
        file.attachments.push(
            serde_json::from_value(serde_json::json!({"mimeType":"application/pdf"})).unwrap(),
        );
        assert_eq!(suggest(&[file, reply], 0), Some(Action::Document));
    }
    #[test]
    fn plan_requires_a_completed_reply() {
        let mut turn = vec![
            msg("user", home::PLAN),
            msg("assistant", "What are your priorities?"),
        ];
        assert_eq!(suggest(&turn, 0), None);
        turn.push(msg("user", "Email, design, lunch"));
        turn.push(msg("assistant", "Here is a plan."));
        assert_eq!(suggest(&turn, 2), None);
        turn[3] = msg("assistant", &"Priority ".repeat(12));
        assert!(matches!(suggest(&turn, 2), Some(Action::CheckIn(_))));
    }
}

#[derive(Default)]
pub struct Review {
    last: Option<(String, String, Option<Action>)>,
    editor: Option<(Entity<InputState>, Entity<InputState>)>,
}

fn notify(ctrl: &AppController, message: impl Into<String>) {
    let _ = ctrl
        .ui_tx
        .send(UiNotification::StatusMessage(message.into()));
}

fn current(ctrl: &AppController, user: &str, answer: &str) -> bool {
    let messages = read_recover(&ctrl.chat_messages);
    !ctrl.is_streaming.load(Ordering::SeqCst)
        && messages.last().is_some_and(|m| m.id == answer)
        && messages
            .iter()
            .rev()
            .find(|m| m.role == ChatRole::User)
            .is_some_and(|m| m.id == user)
        && ctrl.home.is_user_turn(user)
}

impl Review {
    pub fn render(
        &mut self,
        ctrl: &Arc<AppController>,
        p: &GestuPalette,
        messages: &[ChatMessage],
        composer: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Div> {
        let answer = &messages.last()?.id;
        let i = messages.iter().rposition(|m| m.role == ChatRole::User)?;
        let user = &messages[i].id;
        if !ctrl.home.is_user_turn(user) {
            return None;
        }
        if !self
            .last
            .as_ref()
            .is_some_and(|(u, a, _)| u == user && a == answer)
        {
            self.last = Some((user.clone(), answer.clone(), suggest(messages, i)));
            self.editor = None;
        }
        let action = self.last.as_ref()?.2.as_ref()?;
        let key = action.key();
        if ctrl.settings.raw().get_bool(key).unwrap_or(false) {
            return None;
        }
        let mut card = div()
            .w_full()
            .max_w(px(738.))
            .mx_auto()
            .flex_shrink_0()
            .px(px(13.))
            .py(px(10.))
            .rounded(px(16.))
            .border_1()
            .border_color(hairline(p))
            .bg(argb_to_hsla(p.surface_container_low))
            .flex()
            .flex_col()
            .gap(px(9.))
            .text_size(px(13.))
            .text_color(argb_to_hsla(p.on_background));
        let (label, glyph) = match action {
            Action::Preference(text) => {
                if !ctrl.settings.is_memory_writes_enabled() {
                    return None;
                }
                card = card.child(format!("Save this preference on this PC?  “{text}”"));
                ("Save preference", IconName::Bookmark)
            }
            Action::Calendar => ("View upcoming", IconName::CalendarDays),
            Action::Document => ("Draft action items request", IconName::FileText),
            Action::CheckIn(start) => {
                if !ctrl.settings.is_scheduling_enabled() || !ctrl.settings.is_commitments_enabled()
                {
                    return None;
                }
                let (time, message) = self.editor.get_or_insert_with(|| {
                    (
                        cx.new(|c| {
                            InputState::new(window, c)
                                .default_value(start.clone())
                                .placeholder("YYYY-MM-DD HH:MM")
                        }),
                        cx.new(|c| {
                            InputState::new(window, c)
                                .default_value("Check in on my next priority")
                                .placeholder("Reminder message")
                        }),
                    )
                });
                card = card
                    .child("Review your check-in · Local time (YYYY-MM-DD HH:MM)")
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(10.))
                            .child(div().w(px(185.)).child(Input::new(time)))
                            .child(div().flex_1().min_w(px(190.)).child(Input::new(message))),
                    );
                ("Set check-in", IconName::Clock)
            }
        };
        let id = user.clone();
        let aid = answer.clone();
        let hide = ctrl.clone();
        let ctrl = ctrl.clone();
        let composer = composer.clone();
        let editor = self.editor.clone();
        let choice = action.clone();
        let apply = home::chip("review-apply", label, glyph, true, p, move |window, cx| {
            if !current(&ctrl, &id, &aid) {
                return;
            }
            match &choice {
                Action::Preference(text) => {
                    if ctrl.settings.is_memory_enabled() && ctrl.home.complete_user_turn(&id) {
                        ctrl.memory_store.store(
                            &format!("preference_{id}"),
                            text,
                            MemoryCategory::Preference,
                            Some("home_preference"),
                        );
                        notify(&ctrl, "Preference saved to Memory.");
                    }
                }
                Action::Calendar => {
                    ctrl.home.complete_user_turn(&id);
                    today::open_upcoming(&ctrl);
                }
                Action::Document => {
                    ctrl.home.complete_user_turn(&id);
                    home::add_draft(
                        &composer,
                        "Extract the action items from the attached document. Include owners and due dates only where stated. Leave this as a draft.",
                        window,
                        cx,
                    );
                }
                Action::CheckIn(_) => {
                    let Some((time, message)) = &editor else {
                        return;
                    };
                    let text = message.read(cx).value().to_string();
                    let time = time.read(cx).value().to_string();
                    let Some(due) = plan_time::validate(time.trim(), Local::now()) else {
                        notify(
                            &ctrl,
                            "Choose a future local time in YYYY-MM-DD HH:MM format.",
                        );
                        return;
                    };
                    if text.trim().is_empty() || text.chars().count() > 240 {
                        notify(&ctrl, "Enter a reminder between 1 and 240 characters.");
                        return;
                    }
                    if ctrl.settings.is_scheduling_enabled()
                        && ctrl.settings.is_commitments_enabled()
                        && ctrl.home.complete_user_turn(&id)
                    {
                        ctrl.commitment_store
                            .add(text.trim(), due, CommitmentBasis::UserRequest);
                        notify(&ctrl, format!("Check-in set for {}.", time.trim()));
                    }
                }
            }
        });
        Some(
            card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(apply)
                    .child(home::chip(
                        "review-dismiss",
                        "Hide this suggestion",
                        IconName::X,
                        false,
                        p,
                        move |_, _| {
                            hide.settings.raw().put_bool(key, true);
                        },
                    )),
            ),
        )
    }
}
