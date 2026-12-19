//! Keep unsolicited stock greetings and sign-offs out of spoken dialogue.
//! The full Chat result and explicit requests for literal speech are separate.
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn literal(request: &str) -> bool {
    let lower = request.to_ascii_lowercase();
    lower.contains("all set")
        || [
            "repeat after me",
            "say exactly",
            "read verbatim",
            "quote exactly",
        ]
        .iter()
        .any(|p| lower.contains(p))
}

/// Only a standalone sentence. Leave "You're all set for Thursday",
/// quotations and instructions that contain those words intact.
fn stock(sentence: &str, persona: &str) -> bool {
    static SIGNOFF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:(?:you['’]?re|you are)\s+)?all\s+set(?:,?\s+([\p{L}'’-]+))?[.!]*$")
            .unwrap()
    });
    let Some(parts) = SIGNOFF.captures(sentence.trim()) else {
        return false;
    };
    parts.get(1).is_none_or(|name| {
        let name = name.as_str().to_lowercase();
        persona
            .to_lowercase()
            .split(['.', ',', '!', '\n'])
            .any(|s| {
                let s = s.trim();
                ["you are ", "you're ", "your name is ", "i am "]
                    .iter()
                    .any(|prefix| s.strip_prefix(prefix) == Some(&name))
            })
    })
}

pub(super) fn clean(text: &str, persona: &str) -> String {
    let mut result = String::new();
    for part in text.split_inclusive(['.', '?', '!']) {
        if !stock(part, persona) {
            result.push_str(part);
        }
    }
    result.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    const PERSONA: &str = "You are Jenny, a helpful voice assistant.";

    #[test]
    fn filters_stock_acknowledgements_on_both_sides_of_a_reply() {
        let text = "You're all set Jenny! The meeting is at seven. You're all set, Jenny!";
        assert_eq!(clean(text, PERSONA), "The meeting is at seven.");
        assert_eq!(clean("You’re all set, Jenny!", PERSONA), "");
        assert_eq!(clean("Youre all set Jenny", PERSONA), "");
        assert_eq!(clean("You're all set, Rowan!", "Your name is Rowan."), "");
        assert_eq!(clean("All set! All set!", PERSONA), "");
    }

    #[test]
    fn protects_requested_words_and_specific_information() {
        for text in [
            "You're all set for Thursday.",
            "Are you all set?",
            "She said, “You're all set, Jenny!”",
            "All set tomorrow.",
            "You're all set, Sam!",
            "Jenny is the assistant.",
        ] {
            assert_eq!(clean(text, PERSONA), text);
        }
        assert!(literal("Please say you're all set Jenny!"));
        assert!(literal("Repeat after me."));
        assert!(!literal("What time did we decide on?"));
    }
}
