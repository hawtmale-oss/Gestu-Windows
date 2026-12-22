//! Desktop feedback is independent of the main window and the model runtime.
mod agent_cursor;
mod feed;
mod native;
mod pulse;
use super::*;
use gestu_storage::settings::AppSettings;
use gestu_tools::activity::{self, Activity, CursorSpeed};
pub(crate) use pulse::Meter;
use pulse::Signal;
use std::sync::Weak;

pub const SHOW: &str = "voice_ticker_visible";
pub const PRIVATE: &str = "voice_ticker_private";
pub const COMPACT: &str = "voice_ticker_compact";
pub const AWAKE: &str = "voice_display_off_awake";
pub const GLOW: &str = "control_edge_glow";
pub const AGENT_CURSOR: &str = "agent_cursor_overlay";
pub const AGENT_CURSOR_SPEED: &str = "agent_cursor_speed";
pub const POSITION: &str = "voice_ticker_position";
pub const OPACITY: &str = "voice_ticker_opacity";
pub const SIZE: &str = "voice_ticker_text";
pub const WIDTH: &str = "voice_ticker_width";

#[allow(dead_code)]
pub(crate) fn set_agent_cursor_speed(speed: CursorSpeed) {
    activity::set_cursor_speed(speed);
}

#[allow(dead_code)]
pub(crate) fn agent_cursor_speed() -> CursorSpeed {
    activity::cursor_speed()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    pos: Option<(i32, i32)>,
    width: i32,
    size: i32,
    opacity: i32,
    compact: bool,
    scroll: i32,
    signal: Signal,
    working: bool,
    card: Option<feed::Card>,
    history: Vec<(String, String, u8)>,
    activity: Option<Activity>,
}
fn position(settings: &AppSettings) -> Option<(i32, i32)> {
    let raw = settings.get_string(POSITION)?;
    let (x, y) = raw.split_once(',')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}
#[derive(Default)]
struct Reveal {
    ended: Option<Instant>,
    over: bool,
    leave: Option<Instant>,
    dismissed: bool,
    wait_for_exit: bool,
    scroll: i32,
}

impl Reveal {
    fn finish_reading(&mut self, now: Instant) {
        self.ended = (!self.dismissed).then_some(now);
    }

    // Newest first. Keep the header solid so there is always a hover target.
    fn opacity(&self, now: Instant, index: usize) -> u8 {
        if self.over {
            return 255;
        }
        let Some(end) = self.ended else {
            return 0;
        };
        let age = now.saturating_duration_since(end).as_secs_f32();
        let hold = if index == 0 { 3.0 } else { 1.0 };
        (255. * (1. - (age - hold) / 3.).clamp(0., 1.)).round() as u8
    }
    fn hover(&mut self, inside: bool, now: Instant) -> bool {
        let old = self.over;
        if inside {
            self.leave = None;
            self.over = !self.wait_for_exit;
        } else {
            self.wait_for_exit = false;
            if now.saturating_duration_since(*self.leave.get_or_insert(now))
                >= Duration::from_millis(220)
            {
                self.over = false;
                self.scroll = 0;
            }
        }
        old != self.over
    }

    fn fold(&mut self) {
        self.ended = None;
        self.dismissed = true;
        self.wait_for_exit = true;
        self.over = false;
        self.scroll = 0;
    }

    fn allowed(&self, private: bool, compact: bool) -> bool {
        !private && (self.over || (!compact && !self.dismissed))
    }
}

fn snapshot(
    c: &AppController,
    active: Option<Activity>,
    signal: Signal,
    reveal: &mut Reveal,
    pinned: bool,
) -> View {
    let s = c.settings.raw();
    let rt = c.active_runtime();
    let allow = !pinned
        && reveal.allowed(
            s.get_bool(PRIVATE).unwrap_or(false),
            s.get_bool(COMPACT).unwrap_or(false),
        );
    let mut card = if allow {
        feed::current(c, &rt, signal, reveal.over)
    } else {
        None
    };
    let now = Instant::now();
    let mut history = Vec::new();
    if allow && reveal.opacity(now, 0) != 0 && card.is_none() && c.voice_mode() {
        let chat = read_recover(&c.chat_messages);
        let mut items = Vec::new();
        for m in chat
            .iter()
            .rev()
            .filter(|m| !m.status_note && matches!(m.role, ChatRole::User | ChatRole::Assistant))
            .take(12)
        {
            if m.role == ChatRole::Assistant && m.tool_calls().is_empty() {
                items.push((String::new(), m.text()));
            }
            if m.role == ChatRole::User {
                if let Some(last) = items.last_mut().filter(|p| p.0.is_empty()) {
                    last.0 = m.text();
                } else {
                    items.push((m.text(), String::new()));
                }
                if items.len() >= 2 {
                    break;
                }
            }
        }
        items.reverse();
        items.truncate(2);
        if !reveal.over {
            for (i, (q, a)) in items.iter().rev().take(2).enumerate() {
                let opacity = reveal.opacity(now, i);
                if opacity != 0 {
                    history.push((
                        gestu_win::tts::prepare_conversational_speech(q),
                        gestu_win::tts::prepare_conversational_speech(a),
                        opacity,
                    ));
                }
            }
        } else if !items.is_empty() {
            let mut lines = Vec::new();
            for (q, a) in items.iter().rev() {
                for (name, raw) in [("You", q), ("Gestu", a)] {
                    let text = gestu_win::tts::prepare_conversational_speech(raw);
                    if !text.trim().is_empty() {
                        lines.push(format!("{name}  {text}"));
                    }
                }
            }
            if !lines.is_empty() {
                card = Some(feed::Card {
                    title: "Recent conversation".into(),
                    text: lines.join("\n"),
                    follow_tail: false,
                });
            }
        }
    }
    let compact = card.is_none() && history.is_empty();
    View {
        pos: position(&c.settings),
        width: s.get_int(WIDTH).unwrap_or(320).clamp(230, 520),
        size: s.get_int(SIZE).unwrap_or(12).clamp(10, 20),
        opacity: s.get_int(OPACITY).unwrap_or(90).clamp(25, 100),
        compact,
        scroll: reveal.scroll,
        signal,
        working: rt.is_active(),
        card,
        history,
        activity: active,
    }
}

pub(crate) fn start(ctrl: Weak<AppController>, shutdown: tokio::sync::watch::Receiver<bool>) {
    let _ = std::thread::Builder::new()
        .name("gestu-desktop-feedback".into())
        .spawn(move || {
            native::run(ctrl, shutdown);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn older_exchange_fades_first_and_hover_restores_both() {
        let mut r = Reveal::default();
        let t = Instant::now();
        r.finish_reading(t);
        assert_eq!(r.opacity(t, 1), 255);
        let midway = t + Duration::from_secs(3);
        assert!(r.opacity(midway, 1) < r.opacity(midway, 0));
        assert_eq!(r.opacity(t + Duration::from_secs(4), 1), 0);
        let done = t + Duration::from_secs(6);
        assert_eq!(r.opacity(done, 0), 0);
        r.hover(true, done);
        assert_eq!(r.opacity(done, 1), 255);
        r.fold();
        r.finish_reading(done);
        assert_eq!(r.opacity(done, 0), 0);
    }

    #[test]
    fn hover_reopens_an_early_fold_and_respects_privacy() {
        let mut reveal = Reveal::default();
        let t = Instant::now();
        assert!(reveal.allowed(false, false));
        assert!(reveal.hover(true, t));
        reveal.fold();
        reveal.hover(true, t);
        assert!(!reveal.allowed(false, false));
        reveal.hover(false, t);
        reveal.hover(true, t);
        assert!(reveal.allowed(false, true));
        assert!(!reveal.allowed(true, false));
        reveal.hover(false, t);
        assert!(reveal.over);
        assert!(reveal.hover(false, t + Duration::from_millis(250)));
        assert!(!reveal.over);
    }
}
