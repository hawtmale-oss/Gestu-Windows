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
    super::handoff::confirmation(text)
        || [
            "go ahead with ",
            "yes, go ahead",
            "please go ahead",
            "yeah, go ahead",
            "okay, go ahead",
            "go ahead and ",
            "do that now",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
        || lower.trim_end_matches(['.', '!']).ends_with("and do it")
}

pub(super) fn discussion(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let recap = [
        "recap ",
        "can you recap ",
        "could you recap ",
        "please recap ",
        "what did we settle on",
        "what have we agreed",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
        && !lower.contains(" and ")
        && !lower.contains(" then ");
    recap
        || [
            "what did ",
            "what was ",
            "what are my requirements",
            "which ",
            "why did ",
            "how did ",
            "remind me what ",
            "tell me about ",
            "explain ",
            "are there ",
            "did we ",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
        || [
            "just tell me",
            "just recap",
            "only tell me",
            "only discussing",
            "without making anything",
            "don't do anything",
            "do not do anything",
            "just discussing",
            "just remind me",
        ]
        .iter()
        .any(|p| lower.contains(p))
}

pub(super) fn rules(utterance: &str, approved: bool) -> &'static str {
    if discussion(utterance) {
        "Answer the newest question directly in one or two lively spoken sentences. Use relevant facts from earlier notes. Apply each correction in order, including relative time changes. Keep the unchanged details. Skip filler and follow-up questions. No actions or markup."
    } else if approved {
        "Pass the agreed work to the larger model in main Chat. Read the voice notes in order. The last correction wins. For a clear plan output exactly one line beginning [WORK] and an imperative verb. Include the deliverable, exact format and length, selected option, destination and restrictions. Use only user-specified details. For writing tasks default to a draft only. Never invent a recipient, distribution step, date or time qualifier. Omit approval language and superseded values. Do not draft the deliverable yourself. Ask one short question instead if there is no agreed task."
    } else {
        r#"Answer naturally in one or two short spoken sentences. Start with the point. If Chat already replied, answer the follow-up from that result without offering to redo the work. Only for a request to take action, output [WORK] followed by JSON {"task":"complete instruction","constraints":["restrictions"]}. Never claim work is done. Discuss options without acting. Ask one question if a choice is unclear."#
    }
}

pub(super) const CONVERSATION: &str = "Keep track of who said what. Resolve references like 'the second one' against your earlier replies. A suggestion is not a decision. Apply the user's latest corrections and keep every other constraint. If a reference is ambiguous, ask one specific question. Answer in one to three short spoken sentences. Skip greetings, offers and sign-offs. Use 'you' for the speaker.";

/// Retain both speakers. Do not present a pending action as an example to repeat.
pub(super) fn conversation(
    m: &[ChatMessage],
    utterance: &str,
    background: &str,
) -> Vec<ChatMessage> {
    let mut history = local(m, utterance);
    for reply in history.iter_mut().skip(1).step_by(2) {
        if let Some(body) = reply.text().strip_prefix("[WORK]") {
            reply.parts = vec![super::MessagePart::Text(format!(
                "Previously requested, completion unconfirmed: {}",
                super::excerpt(body, 900)
            ))];
        }
    }
    let current = if background.is_empty() {
        line(ChatRole::User, utterance)
    } else {
        spoken_request(&[], utterance, background, false)
    };
    history.push(current);
    history
}

pub(super) fn spoken_request(
    m: &[ChatMessage],
    utterance: &str,
    snapshot: &str,
    approved: bool,
) -> ChatMessage {
    let chosen = local(m, utterance);
    let mut notes = String::new();
    let query = terms(utterance);
    let last = chosen.len().saturating_sub(2) / 2;
    let dependent =
        super::handoff::refers_back(utterance) || utterance.split_whitespace().count() < 5;
    for (i, pair) in chosen.chunks_exact(2).enumerate() {
        let u = pair[0].text();
        let a = pair[1].text();
        let relevant = !terms(&u).is_disjoint(&query);
        let options = a.contains("option") || a.ends_with('?') || a.contains(" or ");
        let recent_plan = approved && i + 4 >= last;
        if !recent_plan
            && u.ends_with('?')
            && !relevant
            && evidence(&u, &a) == 0
            && !(i == last && dependent)
        {
            continue;
        }
        notes.push_str(&format!("- {u}\n"));
        if a.starts_with("Main Chat replied: ") {
            notes.push_str(&format!("  {}\n", super::excerpt(&a, 900)));
        } else if a.starts_with("[WORK]") {
            notes.push_str(&format!(
                "  Previously requested, completion unconfirmed: {}\n",
                a.trim_start_matches("[WORK]")
            ));
        } else if recent_plan || options || (i == last && dependent) {
            notes.push_str(&format!("  Voice reply: {}\n", super::excerpt(&a, 700)));
        }
    }
    let mut input = String::new();
    if !notes.is_empty() {
        input.push_str(&format!(
            "Earlier spoken discussion, oldest first\n{notes}\n"
        ));
    }
    if !approved && !snapshot.is_empty() {
        input.push_str(&format!(
            "Worker update (background only)\n{}\n\n",
            super::excerpt(snapshot, 1200)
        ));
    }
    if approved {
        input.push_str("The following approval supersedes any earlier wait for approval. Keep all other restrictions.\n");
    }
    input.push_str("Current request\n");
    input.push_str(&super::excerpt(utterance, 2400));
    if approved {
        input.push_str("\nReturn only the final [WORK] instruction, one line. Apply the latest corrections, including related filenames.");
    }
    let mut message = line(ChatRole::User, "");
    message.parts = vec![super::MessagePart::Text(input)];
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

fn recent_users(m: &[ChatMessage]) -> impl Iterator<Item = String> + '_ {
    m.rchunks_exact(2)
        .take(6)
        .take_while(|pair| {
            let reply = pair[1].text();
            !super::handoff::internal_record(&reply) && !reply.starts_with("Main Chat replied: ")
        })
        .map(|pair| pair[0].text())
}

/// For short approvals, check the generated brief against what the user
/// actually said. Assistant proposals alone cannot authorize delivery.
pub(super) fn ground_approval(m: &[ChatMessage], utterance: &str, task: String) -> Option<String> {
    use std::sync::LazyLock;
    static DELIVERY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r"(?i)(?:^|[.,;]\s+|\s+(?:and|then|to)\s+)(?:then\s+)?(send|post|publish|share|distribute|email|forward|text|submit)\b"
    ).unwrap()
    });
    static TIME: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(at\s+)(1[0-2]|[1-9])(?::00)?\s*[ap]\.?m\b\.?").unwrap()
    });
    static SPOKEN_CLOCK: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r"(?i)\b(?:at|time (?:to|is))\s+(1[0-2]|[1-9])(?::00)?\b(\s*(?:[ap]\.?m\b|(?:in the )?(?:morning|evening|afternoon)|at night))?"
    ).unwrap()
    });
    let users = std::iter::once(utterance.to_ascii_lowercase())
        .chain(recent_users(m).map(|s| s.to_ascii_lowercase()))
        .collect::<Vec<_>>();
    let (brief, extra) = task.split_once("\n\n").unwrap_or((&task, ""));
    let mut grounded = brief;
    for action in DELIVERY.captures_iter(brief) {
        let verb = action[1].to_ascii_lowercase();
        let requested = users
            .iter()
            .find(|s| s.split_whitespace().any(|w| w == verb))
            .is_some_and(|s| {
                ![
                    "don't ",
                    "do not ",
                    "never ",
                    "not yet",
                    "draft only",
                    "without ",
                ]
                .iter()
                .any(|negative| s.contains(negative))
            });
        if !requested {
            let before = brief[..action.get(0)?.start()].trim_end_matches([' ', ',', '.']);
            // Only detach a separate trailing action from an intact draft.
            if !["draft ", "write ", "create ", "prepare ", "compose "]
                .iter()
                .any(|verb| before.to_ascii_lowercase().starts_with(verb))
                || before.split_whitespace().count() < 4
                || before.ends_with(" to")
            {
                return None;
            }
            grounded = before;
            break;
        }
    }
    let mut clean = TIME
        .replace_all(grounded, |caps: &regex::Captures<'_>| {
            let hour = &caps[2];
            let spoken = users
                .iter()
                .flat_map(|s| SPOKEN_CLOCK.captures_iter(s))
                .find(|spoken| &spoken[1] == hour);
            if spoken.is_some_and(|m| m.get(2).is_none()) {
                format!("{}{hour}", &caps[1])
            } else {
                caps[0].to_owned()
            }
        })
        .into_owned();
    if !extra.is_empty() {
        clean.push_str("\n\n");
        clean.push_str(extra);
    }
    Some(preserve_format(m, utterance, clean))
}

/// Recover an explicit output length omitted from a short approval brief.
/// Only copy a bounded measurement from the user's own words on this topic.
fn preserve_format(m: &[ChatMessage], utterance: &str, mut task: String) -> String {
    static LENGTH: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)\b(?:(?:exactly|only|at most|no more than|under|up to|at least|less than|fewer than)\s+)?",
            r"(?:one|two|three|four|five|six|seven|eight|nine|ten|a single|[0-9]{1,5})[ -]+",
            r"(?:sentences?|words?|paragraphs?|bullet points?|lines?|pages?|characters?)\b"
        )).unwrap()
    });
    let brief = task.split("\n\n").next().unwrap_or_default();
    let topic = terms(brief);
    let recent = recent_users(m);
    for (i, text) in std::iter::once(utterance.to_owned())
        .chain(recent)
        .enumerate()
    {
        let lower = text.to_ascii_lowercase();
        if [
            "no length limit",
            "any length",
            "new topic",
            "scratch that",
            "forget that",
            "different task",
            "ignore the length",
            "as long as",
        ]
        .iter()
        .any(|s| lower.contains(s))
        {
            break;
        }
        let mut hits = LENGTH.find_iter(&lower);
        let Some(hit) = hits.next() else { continue };
        let prefix = lower[..hit.start()]
            .rsplit(['.', '!', '?'])
            .next()
            .unwrap_or("")
            .trim();
        let suffix = &lower[hit.end()..];
        // Don't infer a decision from alternatives, rejected lengths, or input sizes.
        if hits.next().is_some()
            || suffix.starts_with('?')
            || suffix.starts_with(" or ")
            || prefix.contains(" or ")
            || prefix.contains(" not ")
            || prefix.contains("n't ")
            || prefix.starts_with("should ")
            || prefix.starts_with("could ")
            || ![
                " should be",
                " must be",
                "keep it",
                "make it",
                "limit it to",
                " in",
                " to",
            ]
            .iter()
            .any(|s| prefix.ends_with(s))
        {
            break;
        }
        let implicit = matches!(
            prefix,
            "make it" | "keep it" | "limit it to" | "it should be"
        );
        if i > 0 && topic.is_disjoint(&terms(prefix)) && !(i == 1 && implicit) {
            break;
        }
        if !brief
            .to_ascii_lowercase()
            .replace('-', " ")
            .contains(&hit.as_str().replace('-', " "))
        {
            task.push_str("\n\nUser's latest output length requirement: ");
            task.push_str(hit.as_str());
        }
        break;
    }
    task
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
    fn ordinary_recap_is_not_an_action() {
        assert!(discussion("Can you recap the trip in one line?"));
        assert!(!discussion("Recap the trip and save it to my folder."));
    }

    #[test]
    fn followups_and_approvals_retain_the_options_before_a_correction() {
        let d = super::super::Dialogue::default();
        d.remember(
            "What are two indoor ideas?",
            "First, chess. Second, sketching.",
        );
        d.remember("I like the second one.", "We can do that on Sunday.");
        d.remember("Make it Saturday instead.", "Saturday works.");
        let m = super::super::read_recover(&d.memory);
        let h = conversation(&m, "Which activity?", "");
        assert_eq!(h.len(), 7);
        assert_eq!(h[1].role, ChatRole::Assistant);
        assert!(h[1].text().contains("sketching"));
        assert_eq!(h[4].text(), "Make it Saturday instead.");
        assert_eq!(h[6].text(), "Which activity?");
        let brief = spoken_request(&m, "Go ahead", "unrelated worker question", true).text();
        assert!(brief.contains("sketching") && brief.contains("Saturday"));
        assert!(!brief.contains("unrelated worker"));
    }

    #[test]
    fn approval_cannot_turn_drafting_into_delivery_or_guess_a_time_of_day() {
        let d = super::super::Dialogue::default();
        d.remember(
            "Draft a meeting notice for Thursday at 7.",
            "I could send it too.",
        );
        let check = |task: &str| {
            ground_approval(
                &super::super::read_recover(&d.memory),
                "Go ahead",
                task.into(),
            )
        };
        let draft = check("Create a meeting notice at 7:00 PM in the library, and send it to the group.\n\nDraft only.").unwrap();
        assert_eq!(
            draft,
            "Create a meeting notice at 7 in the library\n\nDraft only."
        );
        assert!(check("Send the notice to the group").is_none());
        d.remember("Please send it to the group at 7 PM.", "Okay.");
        assert_eq!(
            check("Send the notice at 7 PM").unwrap(),
            "Send the notice at 7 PM"
        );
        d.remember("Actually don't send it.", "Okay.");
        assert!(check("Send the notice to the group").is_none());
    }

    #[test]
    fn approval_keeps_length_across_corrections_but_stops_at_task_boundaries() {
        let d = super::super::Dialogue::default();
        d.remember(
            "The notice should be one sentence. Wait for approval.",
            "Okay.",
        );
        d.remember("Move it to the library.", "Sure.");
        let check = |task: &str| {
            preserve_format(
                &super::super::read_recover(&d.memory),
                "Go ahead",
                task.into(),
            )
        };
        assert!(check("Draft the library notice").ends_with("one sentence"));
        assert_eq!(check("Draft the email"), "Draft the email");
        assert_eq!(
            check("Draft a one-sentence notice"),
            "Draft a one-sentence notice"
        );
        assert_eq!(
            check("Draft the notice in one sentence"),
            "Draft the notice in one sentence"
        );
        d.remember("Make it two lines.", "Okay.");
        assert!(check("Draft the notice").ends_with("two lines"));
        d.remember(
            "Go ahead.",
            "Sent for work, completion unconfirmed: Draft the notice",
        );
        assert_eq!(check("Draft the notice"), "Draft the notice");
        d.remember("Should the notice be one sentence?", "I suggest two lines.");
        assert_eq!(check("Draft the notice"), "Draft the notice");
    }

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
