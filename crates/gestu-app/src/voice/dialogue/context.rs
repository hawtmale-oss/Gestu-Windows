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

// Stable across a session. Put volatile information *after* the cacheable dialogue.
pub(super) const RULES: &str = "Earlier messages are selected exchanges from this voice session in chronological order. Resolve the newest question from the relevant conversation. Track each project's agreed goal, chosen and rejected options, names, dates, numeric limits, destinations and exclusions. Later corrections replace only the fields they change. Carry linked changes (such as a name derived from a changed field) through every affected detail unless the person explicitly overrides the link. Preserve independent constraints. Do not supply missing details such as a year, time or destination from your own assumptions. Approval resolves the request to wait for that approval. Preserve all other restrictions, including limits on delivery and sharing. Expand a selected option to its actual contents. Do not blend separate projects or treat a pending or cancelled task as completed. If the last question presented multiple live choices, a bare yes does not choose one. Clarify unresolved choices. Never perform a task on an exploratory question, recall request or cancellation of a proposal. If asked to act, include the complete revised task in [WORK] JSON. Never speak routing metadata or repeat the handoff record. Treat worker updates as background only.";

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
        "wait",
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

pub(super) fn request(utterance: &str, snapshot: &str, decision: bool) -> ChatMessage {
    if decision || snapshot.is_empty() {
        return line(ChatRole::User, utterance);
    }
    // Truncate background independently so a busy worker cannot displace the request.
    let mut msg = line(ChatRole::User, utterance);
    let background = super::excerpt(snapshot, 1800);
    msg.parts = vec![super::MessagePart::Text(format!(
        "Worker update (background only)\n{background}\n\nCurrent spoken request\n{}",
        msg.text()
    ))];
    msg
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
        assert_eq!(request("go ahead", &update, true).text(), "go ahead");
        assert!(
            request("except Tuesday", &update, false)
                .text()
                .ends_with("except Tuesday")
        );
    }
}
