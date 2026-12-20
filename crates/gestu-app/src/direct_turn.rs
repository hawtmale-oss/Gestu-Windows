//! Route explicit single clicks while keeping inspection available on complex turns.
use gestu_llm::direct::{DirectTurn, Route};
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn select(text: &str, voice: bool) -> Option<DirectTurn> {
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https?://[^\s<>"']+"#).unwrap());
    static ACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(?:reply|respond|say|answer)(?:\s+with)?(?:\s+only)?\s+["“']?([\pL\d -]{1,32})["”']?[.!]?\s*$"#).unwrap()
    });
    static UNSUPPORTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(if|unless|until|after|before|verify|confirm|check|repeat|twice|right|double|hover|drag|hold|type|enter|fill|scroll|press|wait|screenshot|report|describe|explain|how|why|whether|couldn't|don't|without|background|profile|tabs?|first|last|second|third|each|every|except|instead|or)\b").unwrap()
    });
    let text = text.trim();
    // Only a spoken approval for a self-contained short draft. Keep the
    // normal tool path for research, files, delivery and multi-step work.
    if voice
        && let Some((brief, receipt)) =
            text.split_once("\n\nThe user just approved this step in the voice conversation.")
    {
        static DRAFT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)^(?:draft|write|compose|create|prepare)\b.*\b(?:notice|announcement|message|reminder|invitation|greeting|caption|blurb|paragraph|note)\b"
        ).unwrap()
        });
        static SHORT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)\b(?:short|brief|one[ -]sentence|single[ -]sentence|1[ -]sentence|two[ -]sentences?)\b"
        ).unwrap()
        });
        static EXTERNAL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)(?:[/\\@]|\b(?:from|based on|using|search|research|find|check|look up|latest|current|verify|read|open|update|edit|save|export|create a file|print|copy|file|folder|document|calendar|website|inbox|screen|browser|clipboard|send|post|publish|share|email|forward|submit|upload|schedule|then)\b)"
        ).unwrap()
        });
        if brief.len() <= 360
            && !brief.contains(['\n', ';', '\u{60}'])
            && DRAFT.is_match(brief)
            && (SHORT.is_match(brief) || SHORT.is_match(receipt))
            && !EXTERNAL.is_match(brief)
        {
            return Some(DirectTurn {
                route: Route::BriefVoice,
                acknowledgement: String::new(),
            });
        }
    }
    if text.is_empty() || text.len() > 400 || text.contains(['\n', ';', '\u{60}']) {
        return None;
    }
    let mut lower = text.to_lowercase();
    let count = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| *w == "click")
        .count();
    if count == 0
        && voice
        && text.len() < 160
        && lower.contains("only")
        && (lower.contains("answer") || lower.contains("number"))
        && !lower.contains("search")
        && lower.split_whitespace().any(|w| {
            matches!(
                w,
                "plus" | "minus" | "times" | "multiply" | "divide" | "add" | "subtract"
            ) || w.contains(['+', '×', '÷'])
        })
    {
        return Some(DirectTurn {
            route: Route::BriefVoice,
            acknowledgement: String::new(),
        });
    }
    if count != 1 {
        return None;
    }
    let mut acknowledgement = "Done.".to_string();
    if let Some(c) = ACK.captures(text) {
        let reply = c[1].trim();
        if !matches!(reply.to_ascii_lowercase().as_str(), "done" | "ok" | "okay") {
            if !text[c.get(1)?.end()..].starts_with(['"', '”', '\'']) {
                return None;
            }
            acknowledgement = reply.to_string();
        } else if !reply.eq_ignore_ascii_case("done") {
            acknowledgement = reply.to_string()
        }
        lower = text[..c.get(0)?.start()].trim().to_lowercase();
    }
    let lower = lower
        .replace("do not use the desktop", "")
        .replace("do not use the browser", "");
    let (before, after) = lower.split_once("click")?;
    let words = before.trim_start();
    if !words.is_empty()
        && ![
            "in ",
            "on ",
            "using ",
            "use ",
            "please ",
            "can you ",
            "could you ",
            "open ",
            "go to ",
            "inspect ",
        ]
        .iter()
        .any(|p| words.starts_with(p))
    {
        return None;
    }
    let after = after
        .trim()
        .trim_end_matches(['.', ',', '!', ' '])
        .trim_end_matches(" then")
        .trim_end_matches(" and")
        .trim();
    if after.is_empty()
        || after.contains(" then ")
        || after.contains(" and ")
        || after.contains(". ")
        || after.contains(" reply")
        || after.contains(" say")
        || after.contains(" respond")
        || lower.contains("do not")
        || lower.contains("not click")
        || UNSUPPORTED.is_match(&lower)
    {
        return None;
    }
    let mut urls = URL.find_iter(text);
    let open = urls
        .next()
        .map(|m| m.as_str().trim_end_matches([',', '.']).to_owned());
    if urls.next().is_some()
        || open.is_some() && !(before.contains("open ") || before.contains("go to "))
    {
        return None;
    }
    let browser = lower.contains("browser")
        || lower.contains("current page")
        || lower.contains("web page")
        || open.is_some();
    let desktop = lower.contains("window") || lower.contains("desktop");
    let route = match (desktop, browser) {
        (true, false) if !lower.contains("open ") => Route::Window,
        (false, true) => Route::Page { open },
        _ => return None,
    };
    Some(DirectTurn {
        route,
        acknowledgement,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_commands() {
        for request in [
            "Click the Publish button in the Editor window once.",
            "In the desktop window named Editor, inspect the UI tree then click the button with number 31 exactly once using its screen coordinates. Do not use the browser. Reply only done.",
            "In the Windows desktop window, name Editor, click the red button exactly once, then say done.",
        ] {
            assert_eq!(select(request, false).unwrap().route, Route::Window);
        }
        assert_eq!(select("On the current browser page, click the green button exactly once, then say \"Done\".",true).unwrap().route,Route::Page{open:None});
        assert_eq!(select("Use the browser to open https://example.org/A then click the button labeled Read. Do not use the desktop. Reply only done.",false).unwrap().route,Route::Page{open:Some("https://example.org/A".into())});
    }
    #[test]
    fn voice_drafts_skip_tools_only_for_standalone_writing() {
        let handoff = |s: &str| {
            format!(
                "{s}\n\nThe user just approved this step in the voice conversation. Preserve the agreed restrictions."
            )
        };
        let simple = handoff("Draft a one-sentence notice for Thursday at 7 in the library.");
        assert_eq!(select(&simple, true).unwrap().route, Route::BriefVoice);
        assert!(select(&simple, false).is_none());
        for task in [
            "Write a short message and send it to Jo.",
            "Draft a short reminder from my calendar.",
            "Write a one-sentence announcement after checking the website.",
            "Create a brief note and save it in the folder.",
            "Draft a technical report.",
        ] {
            assert!(select(&handoff(task), true).is_none());
        }
    }

    #[test]
    fn complex_or_conditional_intents_keep_all_tools() {
        for s in [
            "Don't click Save in the Editor window",
            "Click Save then close the window",
            "Click Publish in the browser and verify the banner",
            "Click the second button in this window",
            "Click OK in the browser if it is ready",
            "How do I click the button in a window?",
            "Click Undo in the browser twice",
            "Double-click the browser button",
            "Click a button",
            "Click Send in the browser. Report the result.",
        ] {
            assert!(select(s, false).is_none(), "{s}");
        }
    }
}
