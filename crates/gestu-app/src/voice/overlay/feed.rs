//! Choose one body for the ticker. Voice has the floor while talking. When
//! quiet, follow the active conversation's public stream, including typed turns.
use super::*;
use crate::turn_runtime::TurnRuntime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Card {
    pub title: String,
    pub text: String,
    pub follow_tail: bool,
}

fn clean(text: &str) -> String {
    gestu_win::tts::prepare_conversational_speech(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn task(rt: &TurnRuntime, now: Instant) -> Option<Card> {
    let running = rt.is_active();
    let draft = if running {
        TurnRuntime::public_tail(&read_recover(&rt.stream_text)).to_owned()
    } else {
        String::new()
    };
    let previous = read_recover(&rt.latest_public).clone();
    if !running {
        let reply = previous.filter(|p| {
            p.final_reply && now.saturating_duration_since(p.at) < Duration::from_secs(8)
        })?;
        let text = clean(&reply.text);
        return (!text.is_empty()).then(|| Card {
            title: "Task · Result".into(),
            text,
            follow_tail: false,
        });
    }
    let draft = clean(&draft);
    let responding = !draft.is_empty();
    let text = if responding {
        draft
    } else {
        previous.map(|p| clean(&p.text)).unwrap_or_default()
    };

    // Use only tool names and a few known status categories. Neither tool
    // arguments/output nor private reasoning belong on an always-on-top window.
    let tool = {
        let tools = read_recover(&rt.active_tools);
        if let Some(progress) = tools.iter().find_map(|t| t.progress(now)) {
            return Some(Card {
                title: "Task in progress".into(),
                text: progress,
                follow_tail: false,
            });
        }
        tools.first().map(|t| humanize_tool_name(&t.name))
    };
    let status = read_recover(&rt.stream_status);
    let mut action = if let Some(name) = tool {
        name
    } else if responding {
        "responding".to_string()
    } else if status.starts_with("Analyzing tool") {
        "checking the result".to_string()
    } else if status.starts_with("Compacting") {
        "organizing context".to_string()
    } else if status.starts_with("Steering queued") {
        "update queued".to_string()
    } else if status.starts_with("Running ") {
        "running a tool".to_string()
    } else {
        "thinking".to_string()
    };
    if let Some(initial) = action.get_mut(..1) {
        initial.make_ascii_uppercase();
    }
    Some(Card {
        title: format!("Task · {action}"),
        text,
        follow_tail: true,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    VoiceInput,
    VoiceReply,
    Task,
}

fn source(signal: Signal, user_speaking: bool, pending: bool) -> Source {
    if signal == Signal::Speaking {
        Source::VoiceReply
    } else if matches!(signal, Signal::Hearing | Signal::Transcribing) || user_speaking || pending {
        Source::VoiceInput
    } else {
        Source::Task
    }
}

pub(super) fn current(
    c: &AppController,
    rt: &TurnRuntime,
    signal: Signal,
    hover: bool,
) -> Option<Card> {
    let voice = c.voice_mode();
    match source(
        signal,
        voice && c.capture.user_has_floor(),
        voice && c.dialogue.busy(),
    ) {
        Source::VoiceReply => {
            let spoken = read_recover(&c.voice_live_status)
                .chars()
                .take(4000)
                .collect::<String>();
            if !spoken.trim().is_empty() {
                return Some(Card {
                    title: "Voice reply".into(),
                    text: clean(&spoken),
                    follow_tail: false,
                });
            }
            return None;
        }
        Source::VoiceInput => {
            let text = if c.dialogue.busy() {
                c.dialogue
                    .ticker_items()
                    .pop()
                    .map(|(q, _)| q)
                    .unwrap_or_default()
            } else if c.capture.hearing_user.load(Ordering::Relaxed)
                && signal != Signal::Transcribing
            {
                TurnRuntime::public_tail(&read_recover(&c.dictation_partial)).to_owned()
            } else {
                String::new()
            };
            return (!text.trim().is_empty()).then(|| Card {
                title: "You".into(),
                text,
                follow_tail: true,
            });
        }
        // Once playback ends the header remains as the hover target. While
        // the worker is active its public progress still has the floor.
        Source::Task if !rt.is_active() && voice => None,
        Source::Task if !rt.is_active() && hover => {
            let last = read_recover(&rt.latest_public)
                .clone()
                .filter(|p| p.final_reply)?;
            let text = clean(&last.text);
            (!text.is_empty()).then(|| Card {
                title: "Task · Result".into(),
                text,
                follow_tail: false,
            })
        }
        Source::Task => task(rt, Instant::now()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn_runtime::PublicExcerpt;

    #[test]
    fn a_conversation_takes_priority_then_yields_to_the_stream() {
        use Signal::*;
        assert_eq!(source(Listening, false, false), Source::Task);
        assert_eq!(source(Hearing, false, false), Source::VoiceInput);
        assert_eq!(source(Listening, true, false), Source::VoiceInput);
        assert_eq!(source(Thinking, false, true), Source::VoiceInput);
        assert_eq!(source(Speaking, false, true), Source::VoiceReply);
        assert_eq!(source(Listening, false, false), Source::Task);
        assert_eq!(source(Thinking, false, false), Source::Task);
        assert_eq!(source(Off, false, false), Source::Task);
    }

    #[test]
    fn follow_public_deltas_across_tools_then_expire_the_result() {
        let rt = TurnRuntime::new("active");
        rt.begin();
        rt.reset_for_turn();
        rt.append_reasoning("private");
        rt.set_status("opaque internal status");
        let now = Instant::now();
        let initial = task(&rt, now).unwrap();
        assert_eq!(initial.title, "Task · Thinking");
        assert!(initial.text.is_empty());
        rt.append_text("Checking one.");
        rt.append_text(" Checking two.");
        assert_eq!(task(&rt, now).unwrap().text, "Checking one. Checking two.");
        *write_recover(&rt.latest_public) = Some(PublicExcerpt {
            at: now,
            text: "Checking two.".into(),
            final_reply: false,
        });
        rt.clear_stream_deltas();
        rt.start_tool(
            "id".into(),
            "execute_shell_command".into(),
            "private arguments",
        );
        let card = task(&rt, now).unwrap();
        assert_eq!(card.title, "Task · Running a command");
        assert_eq!(card.text, "Checking two.");
        let waiting = task(&rt, now + Duration::from_secs(13)).unwrap();
        assert!(waiting.text.contains("waiting for output") && !waiting.text.contains("private"));
        rt.finish_tool("id", "execute_shell_command");
        rt.start_tool(
            "scan".into(),
            "execute_shell_command".into(),
            r#"{"command":"Get-ChildItem -Recurse private"}"#,
        );
        let scan = task(&rt, now + Duration::from_secs(80)).unwrap();
        assert!(scan.text.contains("Scanning files") && !scan.text.contains("private"));
        assert!(task(&TurnRuntime::new("other"), now).is_none());
        *write_recover(&rt.latest_public) = Some(PublicExcerpt {
            at: now,
            text: "Both passed.".into(),
            final_reply: true,
        });
        rt.finish_turn();
        assert_eq!(task(&rt, now).unwrap().text, "Both passed.");
        assert!(task(&rt, now + Duration::from_secs(9)).is_none());
        rt.reset_for_turn();
        assert!(task(&rt, now).is_none());
        assert!(TurnRuntime::public_tail(&format!("{} done", "界".repeat(800))).ends_with(" done"));
    }
}
