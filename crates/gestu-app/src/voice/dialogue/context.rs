//! Project an in-memory voice session into a bounded, cache-friendly prompt.
//! Keep original roles and wording. No second model call or summary of a summary.
use super::{ChatMessage, ChatRole, line};
use std::collections::{BTreeSet, HashSet};

const ARCHIVE_PAIRS: usize = 256;
const ARCHIVE_CHARS: usize = 240_000;

pub(super) fn trim(m: &mut Vec<ChatMessage>) {
    let keep = tail(m, ARCHIVE_PAIRS, ARCHIVE_CHARS).len();
    m.drain(..m.len() - keep);
}

fn tail(m: &[ChatMessage], pairs: usize, budget: usize) -> &[ChatMessage] {
    let mut used = 0;
    let keep = m
        .rchunks_exact(2)
        .take(pairs)
        .take_while(|pair| {
            used += pair.iter().map(|v| v.text().chars().count()).sum::<usize>();
            used <= budget
        })
        .count();
    &m[m.len() - keep * 2..]
}

pub(super) fn automatic(m: &[ChatMessage]) -> Vec<ChatMessage> {
    tail(m, 16, 12_000).to_vec()
}

// Keep style and routing stable. Supply only relevant past options and the
// user's own decisions, rather than a series of replies to imitate.
pub(super) fn decision(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    super::handoff::confirmation(text) || ["go ahead with ", "yes, go ahead", "please go ahead", "yeah, go ahead",
        "okay, go ahead", "go ahead and ", "do that now"].iter().any(|p| lower.starts_with(p))
        || lower.trim_end_matches(['.', '!']).ends_with("and do it")
}

pub(super) fn discussion(text:&str)->bool {
    let lower=text.trim().to_ascii_lowercase();
    ["what did ", "what was ", "what are my requirements", "which ", "why did ", "how did ",
        "remind me what ", "tell me about ", "explain ", "are there ", "did we "]
        .iter().any(|p|lower.starts_with(p))
        || ["just tell me", "just recap", "only tell me", "only discussing", "without making anything",
            "don't do anything", "do not do anything", "just discussing", "just remind me"]
            .iter().any(|p|lower.contains(p))
}

pub(super) fn rules(utterance:&str, approved:bool) -> &'static str {
    if discussion(utterance) {
        "Answer the newest question directly in one or two lively spoken sentences. Use relevant facts from earlier notes. Later changes replace older details. Skip filler and follow-up questions. No actions or markup."
    } else if approved {
        "You are a task dispatcher. The user's last correction wins. Read the notes in order. Output exactly one line beginning [WORK] and an imperative verb. State only the revised task, chosen option contents, destination and restrictions for the active project. Approval is now granted. Never draft the deliverable, add details or repeat obsolete values. Ask a question instead if there is no agreed task."
    } else {
        r#"Answer naturally in one or two short spoken sentences. Start with the point. Only for a request to take action, output [WORK] followed by JSON {"task":"complete instruction","constraints":["restrictions"]}. Never claim work is done. Discuss options without acting. Ask one question if a choice is unclear."#
    }
}

pub(super) fn spoken_request(m: &[ChatMessage], utterance: &str, snapshot: &str, approved: bool) -> ChatMessage {
    let chosen = local(m, utterance);
    let mut notes = String::new();
    let query = terms(utterance);
    let last = chosen.len().saturating_sub(2)/2;
    let dependent=super::handoff::refers_back(utterance) || utterance.split_whitespace().count() < 5;
    for (i,pair) in chosen.chunks_exact(2).enumerate() {
        let u=pair[0].text();
        let a=pair[1].text();
        let relevant = !terms(&u).is_disjoint(&query);
        let options = a.contains("option") || a.ends_with('?') || a.contains(" or ");
        if u.ends_with('?') && !relevant && evidence(&u,&a)==0 && !(i==last && dependent) { continue; }
        notes.push_str(&format!("- {u}\n"));
        if a.starts_with("[WORK]") {
            notes.push_str(&format!("  Previously requested, completion unconfirmed: {}\n",a.trim_start_matches("[WORK]")));
        } else if options || (i==last && (dependent || approved)) {
            notes.push_str(&format!("  Voice reply: {}\n",super::excerpt(&a,700)));
        }
    }
    let mut input = String::new();
    if !notes.is_empty(){ input.push_str(&format!("Earlier spoken discussion, oldest first\n{notes}\n")); }
    if !approved && !snapshot.is_empty(){input.push_str(&format!("Worker update (background only)\n{}\n\n",super::excerpt(snapshot,1200)));}
    if approved { input.push_str("The following approval supersedes any earlier wait for approval. Keep all other restrictions.\n"); }
    input.push_str("Current request\n");
    input.push_str(&super::excerpt(utterance,2400));
    if approved { input.push_str("\nReturn only the final [WORK] instruction, one line. Apply the latest corrections, including related filenames."); }
    let mut message=line(ChatRole::User,"");
    message.parts=vec![super::MessagePart::Text(input)];
    message
}

fn terms(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() >= 4 || s.chars().any(|c| c.is_ascii_digit()))
        .map(str::to_lowercase)
        .filter(|s| {
            !matches!(
                s.as_str(),
                "what"
                    | "when"
                    | "where"
                    | "with"
                    | "about"
                    | "could"
                    | "should"
                    | "would"
                    | "please"
                    | "that"
                    | "this"
                    | "have"
                    | "from"
                    | "those"
                    | "make"
                    | "more"
                    | "tell"
                    | "only"
                    | "just"
                    | "then"
                    | "were"
                    | "there"
                    | "your"
                    | "again"
                    | "which"
                    | "want"
                    | "yeah"
                    | "ahead"
                    | "them"
                    | "something"
                    | "give"
                    | "some"
            )
        })
        .collect()
}

fn evidence(user: &str, assistant: &str) -> u32 {
    let s = user.to_lowercase();
    let mut score = 0;
    if [
        "instead",
        "change",
        "correction",
        "actually",
        "replace",
        "forget",
        "cancel",
        "decided",
        "keep",
        "ruled out",
        "no longer",
        "wait for",
        "unless",
        "except",
    ]
    .iter()
    .any(|word| s.contains(word))
    {
        score += 5;
    }
    if [
        "choose",
        "prefer",
        "option",
        "first one",
        "second one",
        "let's",
        "let us",
        "use ",
        "save ",
        "only ",
        "exclude",
        "never ",
        "don't",
        "do not",
        "must ",
        "leave out",
        "without ",
        "no ",
        "limit",
        "hold off",
        "different project",
    ]
    .iter()
    .any(|word| s.contains(word))
    {
        score += 4;
    }
    if s.chars().any(|v| v.is_ascii_digit()) || s.contains(['/', '\\']) {
        score += 3;
    }
    if assistant.starts_with("Sent for work, completion unconfirmed:") {
        score += 7;
    }
    score
}

pub(super) fn local(m: &[ChatMessage], utterance: &str) -> Vec<ChatMessage> {
    // Advance the recent boundary in blocks. Most follow-ups simply extend
    // llama.cpp's KV prefix instead of dropping a message at its front.
    let count = m.len() / 2;
    let recent = tail(m, 4 + count % 4, 12_000);
    let old = (m.len() - recent.len()) / 2;

    let mut query = terms(utterance);
    for msg in m.iter().rev().skip(1).take(1) {
        query.extend(terms(&msg.text()));
    }
    // A phrase recurring throughout the session is a poor retrieval key.
    // Do not let a dozen mentions of a side topic evict a single correction.
    let words: Vec<_> = m.chunks_exact(2).map(|p| terms(&p[0].text())).collect();
    query.retain(|term| words.iter().filter(|w| w.contains(term)).count() <= (count / 5).max(2));
    let mut ranked = Vec::new();
    for (i, pair) in m[..old * 2].chunks_exact(2).enumerate() {
        let u = pair[0].text();
        let a = pair[1].text();
        let priority = evidence(&u, &a);
        let matches = words[i].intersection(&query).count().min(4) as u32;
        let score = priority * 4 + 3 * matches + if i < 2 { 10 } else { 0 };
        if score > 0 {
            ranked.push((score, i, u.chars().count() + a.chars().count()));
        }
    }
    ranked.sort_unstable_by(|a, b| b.cmp(a));
    let mut selected = BTreeSet::new();
    let mut budget = 12_000;
    let mut incidental = 0;
    for (score, i, cost) in ranked {
        if selected.len() >= 12 {
            break;
        }
        if score < 10 {
            incidental += 1;
            if incidental > 2 {
                continue;
            }
        }
        if budget >= cost {
            budget -= cost;
            selected.insert(i);
        }
    }
    let mut history = Vec::with_capacity(selected.len() * 2 + recent.len());
    for i in selected {
        history.extend_from_slice(&m[i * 2..i * 2 + 2]);
    }
    history.extend_from_slice(recent);
    // Preserve the actual work brief as a handoff example, never as spoken prose.
    for msg in history.iter_mut().filter(|m| m.role == ChatRole::Assistant) {
        if let Some(record) = msg
            .text()
            .strip_prefix("Sent for work, completion unconfirmed: ")
        {
            let (task, rest) = record
                .split_once("\n\nAgreed constraints\n")
                .unwrap_or((record, ""));
            let constraints: Vec<_> = rest.lines().filter_map(|v| v.strip_prefix("- ")).collect();
            let body = serde_json::json!({"task":task, "constraints":constraints});
            msg.parts = vec![super::MessagePart::Text(format!("[WORK] {body}"))];
        }
    }
    history
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retrieves_old_choices_and_corrections_in_order_without_repeating_them() {
        let d = super::super::Dialogue::default();
        for i in 0..160 {
            let u = match i {
                0 => "Plan the orchid exhibit. No outdoor lights. Wait.",
                26 => "I prefer the second option, lavender walls.",
                85 => "Correction, use the turquoise walls instead.",
                _ => "How do I find the toolbar?",
            };
            d.remember(u, "Understood.");
        }
        let m = super::super::read_recover(&d.memory);
        let h = local(&m, "Go ahead with the orchid exhibit.");
        let text = h.iter().map(|v| v.text()).collect::<Vec<_>>().join(" ");
        assert!(text.contains("No outdoor lights"));
        assert!(text.find("lavender").unwrap() < text.find("turquoise").unwrap());
        assert_eq!(text.matches("turquoise").count(), 1);
        assert!(h.len() <= 38 && text.chars().count() <= 24_000);
        assert_eq!(automatic(&m).len(), 32);
    }

    #[test]
    fn previous_work_is_context_not_a_spoken_response() {
        let pair = [
            line(ChatRole::User, "Please carry out the plan."),
            line(
                ChatRole::Assistant,
                "Sent for work, completion unconfirmed: Write a draft\n\nAgreed constraints\n- No sharing",
            ),
        ];
        let reply = local(&pair, "Change the title")[1].text();
        assert!(reply.starts_with("[WORK] ") && reply.contains("No sharing"));
        assert!(!reply.contains("Sent for work"));
        assert!(pair[1].text().starts_with("Sent for work"));
    }

    #[test]
    fn snapshot_cannot_replace_a_confirmation_or_truncate_the_last_words() {
        let update = "stale question ".repeat(1000);
        let approved = spoken_request(&[], "go ahead", &update, true).text();
        assert!(approved.contains("Current request\ngo ahead") && !approved.contains("stale"));
        assert!(
            spoken_request(&[], "except Tuesday", &update, false)
                .text()
                .ends_with("except Tuesday")
        );
    }
}
