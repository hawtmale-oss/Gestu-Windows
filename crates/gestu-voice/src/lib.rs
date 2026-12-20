//! Offline speech worker, neural voice catalog, and high-accuracy ASR pipeline for Gestu.
pub mod asr_catalog;
pub mod audio;
pub mod catalog;
pub mod pack;
pub mod preprocess;
pub mod store;
mod worker;
pub use worker::{ListenOptions, SpeakOptions, run, run_listen_with_options, run_with_options};
pub const JENNY_LABEL: &str = "Jenny · Sherpa-ONNX";
pub const WORKER_ARG: &str = "--gestu-speech-worker";

/// Explicit playback cues only. Leave the request (including proper names,
/// punctuation and numbers) intact. Never forward arbitrary speaker audio.
pub fn interruption_remainder(text: &str) -> Option<&str> {
    let text = text.trim();
    for cue in [
        "hold on",
        "wait a second",
        "wait a sec",
        "stop speaking",
        "stop talking",
        "stopped talking",
        "one more thing",
        "one more ting",
        "excuse me",
        "hey gestu",
        "hey agent",
        "hey g",
        "hang on",
        "let me interrupt",
    ] {
        if let Some(prefix) = text.get(..cue.len())
            && prefix.eq_ignore_ascii_case(cue)
        {
            let rest = &text[cue.len()..];
            if !rest.starts_with(char::is_alphanumeric) {
                return Some(rest.trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | '—')
                }));
            }
        }
    }
    None
}

#[test]
fn interrupt_preserves_follow_up_without_matching_ambient_speech() {
    assert_eq!(
        interruption_remainder("Hold on, change that to $12.50."),
        Some("change that to $12.50.")
    );
    assert_eq!(interruption_remainder("STOP TALKING!"), Some(""));
    assert_eq!(
        interruption_remainder("Stopped talking, what is next?"),
        Some("what is next?")
    );
    assert_eq!(interruption_remainder("They said hold on."), None);
    assert_eq!(interruption_remainder("Hold onto that file"), None);
    assert_eq!(interruption_remainder("Stop listening"), None);
}
