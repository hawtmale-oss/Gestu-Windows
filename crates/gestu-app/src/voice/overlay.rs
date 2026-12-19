//! Desktop feedback is independent of the main window and the model runtime.
mod native;
use super::*;
use gestu_storage::settings::AppSettings;
use gestu_tools::activity::{self, Activity};
use std::sync::Weak;

pub const SHOW: &str = "voice_ticker_visible";
pub const PRIVATE: &str = "voice_ticker_private";
pub const COMPACT: &str = "voice_ticker_compact";
pub const AWAKE: &str = "voice_display_off_awake";
pub const GLOW: &str = "control_edge_glow";
pub const POSITION: &str = "voice_ticker_position";
pub const OPACITY: &str = "voice_ticker_opacity";
pub const SIZE: &str = "voice_ticker_text";
pub const WIDTH: &str = "voice_ticker_width";

#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    pos: Option<(i32, i32)>,
    width: i32,
    size: i32,
    opacity: i32,
    compact: bool,
    status: String,
    items: Vec<(String, String)>,
    activity: Option<Activity>,
}
fn summarize(s: &str) -> String {
    let clean = gestu_win::tts::prepare_conversational_speech(s);
    let line = super::dialogue::first_sentence(&clean).unwrap_or(&clean);
    if line.chars().count() <= 84 {
        return line.to_owned();
    }
    let short: String = line.chars().take(80).collect();
    let start = short
        .rsplit_once(' ')
        .filter(|(prefix, _)| prefix.len() > 42)
        .map_or(short.as_str(), |(prefix, _)| prefix);
    format!("{start}…")
}
fn position(settings: &AppSettings) -> Option<(i32, i32)> {
    let raw = settings.get_string(POSITION)?;
    let (x, y) = raw.split_once(',')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}
fn snapshot(c: &AppController, active: Option<Activity>) -> View {
    let s = c.settings.raw();
    let compact = s.get_bool(COMPACT).unwrap_or(false) || s.get_bool(PRIVATE).unwrap_or(false);
    let status = match active {
        Some(Activity::Input) => "Controlling",
        Some(Activity::Reading) => "Reading screen",
        None => match c.voice_phase() {
            VoicePhase::Off => "Voice off",
            VoicePhase::Starting => "Starting",
            VoicePhase::Waiting => "Standby",
            VoicePhase::Processing => "Transcribing",
            VoicePhase::Listening if c.is_streaming.load(Ordering::SeqCst) => "Listening · Working",
            VoicePhase::Listening => "Listening",
            VoicePhase::Thinking => "Thinking",
            VoicePhase::Speaking => "Speaking",
        },
    };
    let mut items = Vec::new();
    if !compact && c.voice_mode() {
        items = c.dialogue.ticker_items();
        if !c.dialogue_enabled() {
            let chat = read_recover(&c.chat_messages).clone();
            for m in chat
                .iter()
                .rev()
                .filter(|m| {
                    !m.status_note && matches!(m.role, ChatRole::User | ChatRole::Assistant)
                })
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
        }
        for (q, a) in &mut items {
            *q = summarize(q);
            *a = summarize(a);
        }
    }
    View {
        pos: position(&c.settings),
        width: s.get_int(WIDTH).unwrap_or(320).clamp(230, 520),
        size: s.get_int(SIZE).unwrap_or(12).clamp(10, 20),
        opacity: s.get_int(OPACITY).unwrap_or(90).clamp(25, 100),
        compact,
        status: status.into(),
        items,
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
    fn summaries_are_short_and_do_not_split_currency() {
        assert_eq!(
            summarize("The bill is 3.25 dollars. Another sentence."),
            "The bill is 3.25 dollars."
        );
        assert!(summarize(&"long text ".repeat(22)).chars().count() <= 84);
    }
}
