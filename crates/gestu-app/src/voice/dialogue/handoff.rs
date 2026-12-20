//! Resolve the spoken decision before crossing into a separate worker history.
use serde::Deserialize;

pub(super) const ROUTING: &str = r#"The messages in this conversation are the live voice discussion. The separate worker snapshot below is background data only. For follow-ups, the spoken discussion takes priority over an unrelated or older worker question.
If the person is exploring options, discuss them without taking action. If they authorize work, including a short confirmation, resolve it from the latest agreed spoken plan. If multiple choices still fit, or the target is unclear, ask one specific spoken question and wait.
For a task, correction, stop request, screen action, file inspection or lookup, return only [WORK] followed by one JSON object with fields "task" (string) and "constraints" (array of strings). The worker cannot hear the conversation. Write a self-contained instruction naming the action, target, selected option and desired outcome. Preserve exact names, numbers, exclusions and corrections. Use only agreed details. Do not send a bare confirmation, unresolved pronouns, a list of alternatives or a transcript. Do not expand scope or claim completion. For an independent, fully specified instruction, [WORK] alone forwards it verbatim. Never include the marker in spoken prose."#;

pub(super) enum Route {
    Speak,
    Clarify,
    Forward(String),
}

#[derive(Deserialize)]
struct Brief {
    task: String,
    #[serde(default)]
    constraints: Vec<String>,
}

pub(super) fn confirmation(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let s = lower.trim_matches(|c: char| c.is_whitespace() || c.is_ascii_punctuation());
    let s = [
        "yeah", "yes", "okay", "ok", "sure", "please", "yep", "alright",
    ]
    .iter()
    .find_map(|prefix| {
        s.strip_prefix(prefix)
            .filter(|v| v.is_empty() || v.starts_with([' ', ',']))
    })
    .unwrap_or(s)
    .trim_start_matches([' ', ',']);
    s.is_empty()
        || matches!(
            s,
            "do it"
                | "do that"
                | "let's do it"
                | "let's do that"
                | "lets do it"
                | "lets do that"
                | "that one"
                | "that's right"
                | "sounds good"
                | "proceed"
                | "go for it"
                | "make it happen"
                | "go with that"
                | "go ahead"
                | "go ahead with that"
                | "go ahead with it"
                | "just go ahead"
                | "go ahead please"
                | "go ahead and do that"
                | "please do"
                | "carry on"
        )
}

pub(super) fn refers_back(text: &str) -> bool {
    let words = text.to_ascii_lowercase();
    confirmation(text)
        || words.split(|c: char| !c.is_alphanumeric()).any(|s| {
            matches!(
                s,
                "that"
                    | "those"
                    | "this"
                    | "these"
                    | "it"
                    | "them"
                    | "former"
                    | "latter"
                    | "previous"
                    | "other"
                    | "option"
                    | "instead"
                    | "same"
                    | "discussed"
                    | "first"
                    | "second"
                    | "third"
            )
        })
}

/// Only treat a marker at a standalone boundary as routing metadata.
/// Older models may still append it after a spoken acknowledgement.
fn payload(answer: &str) -> Option<&str> {
    let upper = answer.to_ascii_uppercase();
    let (idx, _) = upper.match_indices("[WORK]").last()?;
    let before = &answer[..idx];
    if !(before.trim().is_empty()
        || before.trim_end_matches([' ', '\t']).ends_with('\n')
        || (before.ends_with(char::is_whitespace) && before.trim_end().ends_with(['.', '!', '?'])))
    {
        return None;
    }
    let rest = answer[idx + 6..].trim();
    if matches!(rest, "" | "." | "!") {
        return Some("");
    }
    if rest.starts_with('{') || rest.starts_with("~~~") || rest.starts_with("```") {
        return Some(rest);
    }
    None
}

pub(super) fn asks_for_choice(s: &str) -> bool {
    let lower = s.trim().to_lowercase();
    let question = lower.rsplit(['.', '!', '\n']).next().unwrap_or("").trim();
    question.ends_with('?') && (question.starts_with("which ") || question.contains(" or "))
}

pub(super) fn internal_record(s: &str) -> bool {
    let start = s.trim_start();
    start.starts_with("Sent for work, completion unconfirmed:")
        || start.starts_with('{')
        || start.starts_with("```json")
}

/// Only an explicit approval in an existing spoken discussion can use a
/// plain brief. This avoids broken JSON escapes in Windows filenames.
pub(super) fn approved(answer: &str, utterance: &str) -> Route {
    if let Some(task) = answer.trim().strip_prefix("[WORK]").map(str::trim)
        && !task.starts_with(['{', '~', '`', '['])
    {
        if task.split_whitespace().count() < 4 || task.contains('?') || confirmation(task) {
            return Route::Clarify;
        }
        // A generated approval suffix is routing metadata, not another
        // document for the main model to locate or a new permission.
        let task = [
            " with the latest approval",
            " with the user's approval",
            " as approved",
            " using the latest corrections from the conversation",
            " using the latest corrections",
        ]
        .iter()
        .find_map(|suffix| task.trim_end_matches('.').strip_suffix(suffix))
        .map(|clean| clean.trim_end_matches([' ', ',']))
        .unwrap_or(task);
        if task.split_whitespace().count() < 4 || confirmation(task) {
            return Route::Clarify;
        }
        let brief = serde_json::json!({"task":task});
        return match resolve(&format!("[WORK] {brief}"), utterance, true) {
            Route::Forward(work) => Route::Forward(format!(
                "{work}\n\nThe user just approved this step in the voice conversation. Preserve the agreed restrictions. This adds no permission to send, post or share anything."
            )),
            other => other,
        };
    }
    resolve(answer, utterance, true)
}

pub(super) fn resolve(answer: &str, utterance: &str, has_voice_context: bool) -> Route {
    if internal_record(answer) {
        return Route::Clarify;
    }
    let Some(body) = payload(answer) else {
        if answer
            .trim_start()
            .to_ascii_uppercase()
            .starts_with("[WORK]")
        {
            return Route::Clarify;
        }
        return Route::Speak;
    };
    let confirm = confirmation(utterance);
    if confirm && !has_voice_context {
        return Route::Clarify;
    }
    if body.is_empty() {
        return if confirm || (has_voice_context && refers_back(utterance)) {
            Route::Clarify
        } else {
            Route::Forward(utterance.to_owned())
        };
    }
    let body = body.trim_matches(['`', '~']).trim();
    let body = body.strip_prefix("json").unwrap_or(body).trim();
    let Ok(brief) = serde_json::from_str::<Brief>(body) else {
        return Route::Clarify;
    };
    let task = brief.task.trim();
    if task.is_empty()
        || confirmation(task)
        || task.starts_with('/')
        || task.to_ascii_uppercase().contains("[WORK]")
        || (refers_back(utterance)
            && (task.eq_ignore_ascii_case(utterance)
                || (task.split_whitespace().count() <= 4 && refers_back(task))))
    {
        return Route::Clarify;
    }
    let mut work = task.to_owned();
    let constraints = brief
        .constraints
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .collect::<Vec<_>>();
    if !constraints.is_empty() {
        work.push_str("\n\nAgreed constraints\n- ");
        work.push_str(&constraints.join("\n- "));
    }
    // Keep precise details from independent requests, but never append a
    // dangling "go ahead" that could reactivate a different worker question.
    if !refers_back(utterance) && !task.eq_ignore_ascii_case(utterance) {
        work.push_str("\n\nOriginal spoken request\n");
        work.push_str(utterance);
    }
    Route::Forward(work)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_approval_keeps_windows_paths_and_rejects_vague_or_unfinished_tasks() {
        let Route::Forward(task) =
            approved(r"[WORK] Save the draft to D:\Review\Draft.csv", "go ahead")
        else {
            panic!()
        };
        assert!(task.starts_with(r"Save the draft to D:\Review\Draft.csv"));
        assert!(task.contains("approved this step"));
        let Route::Forward(brief) = approved(
            "[WORK] Draft the notice for Thursday, with the latest approval.",
            "go ahead",
        ) else {
            panic!()
        };
        assert!(brief.starts_with("Draft the notice for Thursday\n"));
        assert!(!brief.contains("latest approval"));
        for reply in [
            "[WORK] Go ahead",
            "[WORK] Should I choose the second?",
            "[WORK] {",
        ] {
            assert!(matches!(approved(reply, "go ahead"), Route::Clarify));
        }
    }

    #[test]
    fn a_choice_is_different_from_approval_and_receipts_are_never_spoken() {
        assert!(asks_for_choice("I can prepare either. PDF or HTML?"));
        assert!(asks_for_choice("Which one should I use?"));
        assert!(!asks_for_choice("Prepare the notes for tomorrow?"));
        assert!(matches!(
            resolve(
                "Sent for work, completion unconfirmed: Create a document",
                "go ahead",
                true
            ),
            Route::Clarify
        ));
    }

    #[test]
    fn confirmation_becomes_selected_task_with_constraints() {
        let answer = r#"[WORK] {"task":"Export the March report as CSV","constraints":["Exclude refunds","Keep the source file"]}"#;
        for words in [
            "Yeah, go ahead.",
            "go ahead with that",
            "OK",
            "Do it",
            "Use the second option",
        ] {
            let Route::Forward(work) = resolve(answer, words, true) else {
                panic!("no handoff");
            };
            assert_eq!(
                work,
                "Export the March report as CSV\n\nAgreed constraints\n- Exclude refunds\n- Keep the source file"
            );
        }
        assert!(matches!(resolve(answer, "Go ahead", false), Route::Clarify));
    }

    #[test]
    fn no_bare_or_malformed_decisions_are_dispatched() {
        for answer in [
            "[WORK]",
            "I'll take care of that. [WORK]",
            "[WORK] {",
            "[WORK] {}",
            r#"[WORK] {"task":"go ahead"}"#,
            r#"[WORK] {"task":"Use that option"}"#,
        ] {
            assert!(matches!(
                resolve(answer, "Yeah, go ahead.", true),
                Route::Clarify
            ));
        }
        assert!(matches!(
            resolve("CSV or PDF?", "Go ahead", true),
            Route::Speak
        ));
        assert!(matches!(
            resolve("[WORK]", "Open the accounts folder", true),
            Route::Forward(_)
        ));
    }
}
