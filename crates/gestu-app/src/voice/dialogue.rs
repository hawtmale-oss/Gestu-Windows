//! A short-lived, tool-free conversation alongside the active work turn.
mod context;
mod handoff;
mod phrasing;
use super::*;
use gestu_llm::engine::TurnEvent;
use handoff::Route;
use std::collections::VecDeque;
use std::sync::RwLock;
use tokio::sync::{mpsc, watch};

struct Report {
    id: String,
    text: String,
    session: Option<u64>,
}

pub struct Dialogue {
    epoch: watch::Sender<u64>,
    thinking: AtomicBool,
    memory: RwLock<Vec<ChatMessage>>,
    pending_input: RwLock<Option<String>>,
    tail: RwLock<Option<String>>,
    results: RwLock<VecDeque<Report>>,
    last_heard: RwLock<Option<(Instant, String)>>,
    ticker: RwLock<Vec<(String, String)>>,
}

impl Default for Dialogue {
    fn default() -> Self {
        Self {
            epoch: watch::channel(0).0,
            thinking: Default::default(),
            memory: Default::default(),
            pending_input: Default::default(),
            tail: Default::default(),
            results: Default::default(),
            last_heard: Default::default(),
            ticker: Default::default(),
        }
    }
}
impl Dialogue {
    pub fn busy(&self) -> bool {
        self.thinking.load(Ordering::SeqCst)
    }
    pub fn interrupt(&self) {
        self.interrupt_speech();
        write_recover(&self.results).clear();
    }
    /// Called with the playback slot locked, after any previous speaker finished.
    fn next_speech(&self, capture: &VoiceCapture) -> Option<(String, String)> {
        if self.busy() || capture.user_has_floor() {
            return None;
        }
        if !capture.waiting.load(Ordering::SeqCst)
            && let Some(tail) = write_recover(&self.tail).take()
        {
            return Some((format!("dialogue-{}", uuid::Uuid::new_v4()), tail));
        }
        let mut pending = write_recover(&self.results);
        while let Some(report) = pending.pop_front() {
            if capture.can_report(report.session) {
                capture.waiting.store(false, Ordering::SeqCst);
                return Some((report.id, report.text));
            }
        }
        None
    }
    /// Interrupt a conversational reply without erasing a completed worker
    /// report that has not yet been spoken. Session reset still clears both.
    pub(super) fn interrupt_speech(&self) {
        self.epoch.send_modify(|e| *e = e.wrapping_add(1));
        self.thinking.store(false, Ordering::SeqCst);
        write_recover(&self.tail).take();
        if let Some(input) = write_recover(&self.pending_input).take() {
            self.remember(&input, "Voice reply interrupted before handoff.");
        }
    }
    pub fn reset(&self) {
        self.interrupt();
        write_recover(&self.memory).clear();
        write_recover(&self.last_heard).take();
        write_recover(&self.ticker).clear();
    }
    /// Only completed playback counts. Interrupted speech may never have reached the user.
    pub(crate) fn heard(&self, text: &str) {
        if !text.trim().is_empty() {
            *write_recover(&self.last_heard) = Some((Instant::now(), excerpt(text, 360)));
        }
    }
    pub(super) fn recent_speech(&self) -> Option<String> {
        read_recover(&self.last_heard)
            .as_ref()
            .filter(|(when, _)| when.elapsed() < Duration::from_secs(90))
            .map(|(_, line)| line.clone())
    }
    pub(crate) fn progress_blocked(&self) -> bool {
        self.busy()
            || read_recover(&self.tail).is_some()
            || !read_recover(&self.results).is_empty()
            || read_recover(&self.last_heard)
                .as_ref()
                .is_some_and(|(when, _)| when.elapsed() < Duration::from_secs(3))
    }
    fn remember(&self, user: &str, reply: &str) {
        let mut items = write_recover(&self.ticker);
        if items.len() >= 2 {
            items.remove(0);
        }
        let preview = reply
            .strip_prefix("Sent for work, completion unconfirmed: ")
            .unwrap_or(reply);
        items.push((excerpt(user, 1200), excerpt(preview, 1800)));
        drop(items);
        let mut m = write_recover(&self.memory);
        m.push(line(ChatRole::User, user));
        m.push(line(ChatRole::Assistant, reply));
        context::trim(&mut m);
    }
    // Replace only the matching pending brief. A reply can be a failure or
    // a question, so record the actual answer without inferring success.
    fn record_reply(&self, request: &str, visible: &str) {
        if request.trim().is_empty() || visible.trim().is_empty() {
            return;
        }
        let pending = format!(
            "Sent for work, completion unconfirmed: {}",
            excerpt(request, 1000)
        );
        let mut memory = write_recover(&self.memory);
        if let Some(entry) = memory
            .iter_mut()
            .rev()
            .find(|msg| msg.role == ChatRole::Assistant && msg.text() == pending)
        {
            *entry = line(
                ChatRole::Assistant,
                &format!("Main Chat replied: {}", excerpt(visible, 1200)),
            );
        }
    }

    pub fn caption(&self) -> Option<String> {
        self.recent_speech()
            .or_else(|| read_recover(&self.memory).last().map(|m| m.text()))
    }

    pub(super) fn ticker_items(&self) -> Vec<(String, String)> {
        let mut items = read_recover(&self.ticker).clone();
        if let Some(input) = read_recover(&self.pending_input).as_ref() {
            if items.len() >= 2 {
                items.remove(0);
            }
            items.push((excerpt(input, 180), String::from("…")));
        }
        items
    }

    /// A pinned ticker can read recent completed turns without copying the
    /// session archive on each refresh. Ending voice clears this source.
    pub(super) fn ticker_log(&self, last: &mut String) -> Option<Vec<ChatMessage>> {
        let memory = read_recover(&self.memory);
        let newest = memory.last().map_or("", |m| m.id.as_str());
        if newest == last {
            return None;
        }
        *last = newest.to_owned();
        Some(memory[memory.len().saturating_sub(120)..].to_vec())
    }
}

/// Retain the latest detail even when the beginning of the message is long.
pub(super) fn excerpt(text: &str, limit: usize) -> String {
    let s = text.trim();
    if s.chars().take(limit + 1).count() <= limit {
        return s.to_owned();
    }
    let start = s.char_indices().nth(limit / 3).unwrap().0;
    let end = s.char_indices().rev().nth(limit - limit / 3 - 2).unwrap().0;
    format!("{}…{}", &s[..start], &s[end..])
}

/// Include the request even after dozens of tool iterations. Never use tool
/// payloads, attachments, internal reasoning, or status notes as spoken context.
fn worker_context(chat: &[ChatMessage], stream: &str) -> String {
    let mut recent = Vec::new();
    let mut goal = None;
    for msg in chat.iter().rev().filter(|m| !m.status_note) {
        if msg.role == ChatRole::User && goal.is_none() {
            let text = msg.text();
            if !text.trim().is_empty() {
                goal = Some(excerpt(&text, 600));
            }
        } else if msg.role == ChatRole::Assistant && recent.len() < 5 {
            let text = msg.text();
            if !text.trim().is_empty() {
                recent.push(excerpt(&text, if recent.is_empty() { 540 } else { 200 }));
            }
        }
        if goal.is_some() && recent.len() == 5 {
            break;
        }
    }
    recent.reverse();
    let mut context = format!(
        "Latest user request: {}\nRecent public replies, oldest first:\n{}",
        goal.unwrap_or_default(),
        recent.join("\n")
    );
    if !stream.trim().is_empty() {
        context.push_str("\nLive public draft (unfinished, may change): ");
        context.push_str(&excerpt(stream, 480));
    }
    context
}

fn line(role: ChatRole, text: &str) -> ChatMessage {
    ChatMessage {
        role,
        id: uuid::Uuid::new_v4().to_string(),
        parts: vec![MessagePart::Text(excerpt(text, 2400))],
        attachments: vec![],
        pending: false,
        status_note: false,
        responses_id: None,
        timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
        stat: None,
        ui_submission: None,
        fallback_service_name: None,
        created_files: vec![],
    }
}

fn correction(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let s = lower.strip_prefix("please ").unwrap_or(&lower);
    [
        "correction ",
        "correction:",
        "correction,",
        "change the ",
        "change that ",
        "instead of ",
        "update the ",
        "revise the ",
        "actually, use ",
        "actually use ",
        "for the final ",
        "when you finish ",
        "when the task finishes ",
    ]
    .iter()
    .any(|prefix| s.starts_with(prefix))
}

fn direct_work(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let s = lower.strip_prefix("please ").unwrap_or(&lower);
    [
        "click ",
        "double click ",
        "type ",
        "press ",
        "scroll ",
        "open ",
        "launch ",
        "switch to ",
        "move the mouse ",
        "run the command ",
        "take a screenshot",
        "close the window",
        "go to ",
    ]
    .iter()
    .any(|prefix| s.starts_with(prefix))
}

// Only trim an unspoken trailing prompt after a complete answer. Never
// remove a standalone clarification or a question offering actual choices.
fn without_filler(mut answer: String, spoken: &str, memory: &[ChatMessage]) -> String {
    let Some(question) = answer.trim_end().strip_suffix('?') else {
        return answer;
    };
    let Some(end) = question.rfind(['.', '!']) else {
        return answer;
    };
    let kept = &answer[..=end];
    let question = question[end + 1..].trim();
    if !kept.starts_with(spoken) || question.contains(" or ") || question.contains('?') {
        return answer;
    }
    let generic = matches!(
        question,
        "What do you think" | "What about you" | "How does that sound"
    );
    let repeated = question.split_whitespace().count() >= 5
        && memory.rchunks_exact(2).take(4).any(|pair| {
            let previous = pair[1].text();
            let Some(previous) = previous.trim_end().strip_suffix('?') else {
                return false;
            };
            let prior = previous.rsplit(['.', '!', '?']).next().unwrap_or("").trim();
            prior.split_whitespace().count() >= 5
                && (question.starts_with(prior) || prior.starts_with(question))
        });
    if generic || repeated {
        answer.truncate(kept.len());
    }
    answer
}

pub(super) fn first_sentence(s: &str) -> Option<&str> {
    // Wait for a word boundary so a decimal or partial control token is never spoken.
    if handoff::internal_record(s)
        || s.trim_start()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("[WORK"))
    {
        return None;
    }
    s.char_indices().find_map(|(idx, ch)| {
        let part = &s[..idx];
        (ch.is_whitespace()
            && part.len() >= 16
            && part.ends_with(['.', '!', '?'])
            && !["Dr.", "Mr.", "Ms.", "e.g.", "i.e."]
                .iter()
                .any(|x| part.ends_with(x)))
        .then_some(part)
        .filter(|part| !part.to_ascii_lowercase().contains("[work]"))
    })
}

impl AppController {
    pub(crate) fn dialogue_enabled(&self) -> bool {
        self.voice_mode() && self.settings.voice_conversational_agent()
    }
    pub(crate) fn speak_worker_result(
        self: &Arc<Self>,
        id: String,
        text: String,
        session: Option<u64>,
    ) {
        if !self.voice_mode() {
            if session.is_none() {
                self.speak_message(id, text);
            }
            return;
        }
        if self.dialogue_enabled() {
            let request = read_recover(&self.chat_messages)
                .iter()
                .rev()
                .find(|msg| msg.role == ChatRole::User && !msg.text().trim().is_empty())
                .map(|msg| msg.text())
                .unwrap_or_default();
            let visible = super::readback::visible_reply(&text);
            let text = visible.as_deref().unwrap_or(&text);
            self.dialogue.record_reply(&request, text);
            let mut items = write_recover(&self.dialogue.ticker);
            let request = excerpt(&request, 1200);
            if let Some(last) = items
                .iter_mut()
                .rev()
                .find(|(q, a)| *q == request || *a == request)
            {
                last.1 = excerpt(text, 1800);
            } else {
                if items.len() >= 2 {
                    items.remove(0);
                }
                items.push((request, excerpt(text, 1800)));
            }
        }
        // Publish before checking the floor so a simultaneous handoff cannot miss us.
        write_recover(&self.dialogue.results).push_back(Report { id, text, session });
        self.play_waiting_result();
    }
    pub(crate) fn play_waiting_result(self: &Arc<Self>) -> bool {
        if !self.voice_mode() {
            return false;
        }
        let owner = write_recover(&self.is_speaking_msg_id);
        if owner.is_some() {
            return false;
        }
        let Some((id, text)) = self.dialogue.next_speech(&self.capture) else {
            return false;
        };
        self.speak_with_slot(owner, id, text);
        read_recover(&self.is_speaking_msg_id).is_some()
    }
    fn say_dialogue(self: &Arc<Self>, text: String) {
        self.speak_message(format!("dialogue-{}", uuid::Uuid::new_v4()), text);
    }
    fn pass_to_worker(self: &Arc<Self>, original: &str, text: String, spoken: &str) {
        let rt = self.active_runtime();
        let record = format!(
            "Sent for work, completion unconfirmed: {}",
            excerpt(&text, 1000)
        );
        self.dialogue.remember(original, &record);
        if self.dialogue_enabled() && rt.is_active() && !text.trim().is_empty() {
            // Acknowledge receipt only. The tool may still be running or awaiting approval.
            let ack = if correction(original) {
                "Got it. I've queued that change."
            } else {
                "Got it. I've queued your request."
            };
            rt.pending_steering_count.fetch_add(1, Ordering::SeqCst);
            rt.steering_queue.enqueue_acknowledged(text, ack.into());
            if spoken.is_empty() {
                self.say_dialogue(ack.into());
            }
            if !self.play_waiting_result() {
                self.hand_back_voice();
            }
            return;
        }
        self.send_composer_message(text);
        if !self.play_waiting_result() {
            self.hand_back_voice();
        }
    }

    pub(super) fn start_dialogue(self: &Arc<Self>, text: &str) -> bool {
        if !self.dialogue_enabled() {
            return false;
        }
        if !self.settings.local_voice_model().is_empty() && !self.local_voice_selected() {
            self.end_voice_session();
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Local voice is paused. Select Load voice in Local AI.".into(),
            ));
            return true;
        }
        let utterance = text.trim().to_owned();
        let has_voice_context = !read_recover(&self.dialogue.memory).is_empty();
        let needs_context =
            handoff::confirmation(text) || (has_voice_context && handoff::refers_back(text));
        if !needs_context
            && (!read_recover(&self.pending_attachments).is_empty()
                || direct_work(text)
                || (self.active_runtime().is_active() && correction(text)))
        {
            self.pass_to_worker(text, utterance, "");
            return true;
        }
        let Some(route) = self.voice_route() else {
            if needs_context {
                self.say_dialogue("Which action and option should I use?".into());
            } else {
                self.pass_to_worker(text, utterance, "");
            }
            return true;
        };
        let mut epoch = self.dialogue.epoch.subscribe();
        *write_recover(&self.dialogue.pending_input) = Some(utterance.clone());
        self.dialogue.thinking.store(true, Ordering::SeqCst);
        let cid = read_recover(&self.current_conversation_id).clone();
        let rt = self.active_runtime();
        let tools = rt
            .active_tools_snapshot()
            .iter()
            .take(4)
            .map(|t| {
                format!(
                    "{} ({}s)",
                    humanize_tool_name(&t.name),
                    t.started_at.elapsed().as_secs()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let chat = read_recover(&self.chat_messages).clone();
        let mut context = if rt.is_active() {
            let stream = excerpt(&read_recover(&rt.stream_text), 480);
            worker_context(&chat, &stream)
        } else {
            worker_context(&chat, "")
        };
        // The local prompt already has the spoken discussion. Injecting the
        // most recent TTS fragment again can turn a sign-off into a pattern.
        if !route.local
            && let Some(heard) = self.dialogue.recent_speech()
        {
            context.push_str("\nLast spoken words (resolve follow-ups like 'why that?'): ");
            context.push_str(&heard);
        }
        let pending = rt
            .steering_queue
            .preview()
            .into_iter()
            .map(|(q, _)| q)
            .chain(rt.steering_queue.snapshot())
            .rev()
            .take(3)
            .map(|s| s.chars().take(240).collect::<String>())
            .collect::<Vec<_>>();
        let routing = handoff::ROUTING;
        // A short acceptance belongs to the spoken proposal. Do not offer
        // another candidate from an unrelated chat, progress line or queue.
        let voice_decision = has_voice_context
            && (handoff::confirmation(&utterance)
                || (route.local && context::decision(&utterance)));
        let persona = self.settings.voice_agent_persona();
        let literal = phrasing::literal(&utterance);
        let stable = format!(
            "You're Gestu's conversational voice. {}\nHave a natural back-and-forth. Answer directly, usually in one to three short spoken sentences. Connect follow-ups to what the person just heard and the latest developments. Explain what changed and why it matters when relevant. Ask a brief follow-up when useful. Avoid repeated updates and canned acknowledgements. Distinguish drafts, intentions, pending requests and confirmed results. You have no tools. Never invent results. {routing}",
            persona,
        );
        let snapshot = format!(
            "Worker active={}\nOperations={}\n{}",
            rt.is_active(),
            if voice_decision { "" } else { &tools },
            if voice_decision {
                "Resolve the acceptance from the voice messages alone. If there is no single agreed plan, ask which one. Return the complete task and constraints when the plan is clear.".into()
            } else if pending.is_empty() {
                context
            } else {
                format!(
                    "{context}\nPending instructions, newest first (not completed): {pending:?}"
                )
            }
        );
        let local = route.local;
        let (prompt, history, open_choice) = {
            let m = read_recover(&self.dialogue.memory);
            if local {
                let open = handoff::confirmation(&utterance)
                    .then(|| m.last().map(|v| v.text()))
                    .flatten()
                    .filter(|s| handoff::asks_for_choice(s));
                let background = if !rt.is_active() && pending.is_empty() && chat.is_empty() {
                    ""
                } else {
                    &snapshot
                };
                let instructions = context::rules(&utterance, voice_decision);
                if voice_decision {
                    let brief = context::spoken_request(&m, &utterance, "", true);
                    (instructions.to_owned(), vec![brief], open)
                } else {
                    let history = context::conversation(&m, &utterance, background);
                    let system = format!(
                        "Voice assistant persona (describes you):\n{persona}\n\n{instructions}\n{}",
                        context::CONVERSATION
                    );
                    (system, history, open)
                }
            } else {
                let mut history = context::automatic(&m);
                history.push(line(ChatRole::User, &utterance));
                (
                    format!("{stable}\nSeparate worker snapshot (context only)\n{snapshot}"),
                    history,
                    None,
                )
            }
        };
        let deadline = if !local {
            Duration::from_secs(10)
        } else if self.voice_llama.status_snapshot().state == LocalEngineState::Ready {
            Duration::from_secs(25)
        } else {
            Duration::from_secs(75)
        };
        let this = self.clone();
        self.runtime.spawn(async move {
            // STT and debug callers may be outside Tokio. The warm speaker owns a timer.
            if let Some(req) = this.active_sherpa_request() {
                this.tts.prewarm(&req);
            }
            let (tx, mut rx) = mpsc::unbounded_channel();
            let turn = async {
                let res = route.engine
                    .run_turn_with_options(
                        TurnParams {
                            candidates: vec![route.candidate.clone()],
                            history,
                            system_prompt: Some(prompt),
                            request_timeout: Some(deadline),
                            allow_tools: false,
                        },
                        None,
                        Some(&tx),
                        None,
                        TurnOptions {
                            total_privacy: Some(local || this.settings.total_privacy_mode()),
                            dry_run: Some(true),
                            wire_tap_agent: Some("main/voice-dialogue".into()),
                            ..Default::default()
                        },
                    )
                    .await;
                drop(tx);
                res
            };
            let mut streamed = String::new();
            let mut spoken = String::new();
            let current = || {
                this.dialogue_enabled()
                    && *read_recover(&this.current_conversation_id) == cid
                    && !this.capture.waiting.load(Ordering::SeqCst)
            };
            let listen = async {
                while let Some(event) = rx.recv().await {
                    match event {
                        TurnEvent::TextDelta(t) if spoken.is_empty() => {
                            streamed.push_str(&t);
                            if open_choice.is_none() && let Some(first) = first_sentence(&streamed)
                                && (literal || phrasing::clean(first, &persona) == first)
                                && current()
                            {
                                spoken = first.to_owned();
                                this.say_dialogue(spoken.clone());
                            }
                        }
                        TurnEvent::Completed {
                            used_service_id,
                            used_model_id,
                            stats,
                            ..
                        } => {
                            this.settings.append_response_stat(
                                crate::state::response_stat_from_turn(
                                    &used_service_id,
                                    &used_model_id,
                                    &stats,
                                    chrono::Utc::now().timestamp_millis(),
                                ),
                            );
                            break;
                        }
                        TurnEvent::Failed(_) => break,
                        _ => {}
                    }
                }
            };
            let run = async { tokio::join!(turn, listen).0 };
            let reply = tokio::select! {
                biased;
                _=epoch.changed()=>return,
                res=tokio::time::timeout(deadline,run)=>match res {
                    Ok(Ok(h))=>h.last().filter(|m|m.role==ChatRole::Assistant).map(|m|m.text()),
                    other => {
                        if local {
                            let reason = match other {
                                Ok(Err(e)) => e.to_string(),
                                _ => "Timed out waiting for the local model.".to_owned(),
                            };
                            let _ = this.ui_tx.send(UiNotification::StatusMessage(
                                format!("Local voice model could not answer. {reason}")));
                        }
                        None
                    }
                }
            };
            // A stock acknowledgement alone contains no answer. Give the
            // local speaker one fresh, tool-free try without its previous
            // replies. It may only speak, never delegate or retry an action.
            let mut reply = reply;
            if local && !literal && !voice_decision && open_choice.is_none()
                && spoken.is_empty() && current()
                && reply.as_deref().is_some_and(|s| !s.trim().is_empty() && phrasing::clean(s, &persona).is_empty())
            {
                let retry = route.engine.run_turn_with_options(
                    TurnParams {
                        candidates: vec![route.candidate],
                        history: vec![line(ChatRole::User, &utterance)],
                        system_prompt: Some("Answer the user's latest words directly in one short sentence. Ask for the missing detail if needed. No names, actions, completion claims or sign-offs.".into()),
                        request_timeout: Some(Duration::from_secs(5)),
                        allow_tools: false,
                    },
                    None, None, None,
                    TurnOptions { total_privacy: Some(true), dry_run: Some(true), ..Default::default() },
                );
                reply = tokio::select! {
                    biased;
                    _ = epoch.changed() => return,
                    result = tokio::time::timeout(Duration::from_secs(5), retry) => result.ok()
                        .and_then(Result::ok)
                        .and_then(|h| h.last().filter(|m| m.role == ChatRole::Assistant).map(|m| m.text()))
                        .filter(|s| !s.to_ascii_uppercase().contains("[WORK]") && !handoff::internal_record(s))
                        .map(|s| phrasing::clean(&s, &persona)).filter(|s| !s.is_empty()),
                };
            }
            if epoch.has_changed().unwrap_or(true) {
                return;
            }
            write_recover(&this.dialogue.pending_input).take();
            this.dialogue.thinking.store(false, Ordering::SeqCst);
            if !current() {
                this.hand_back_voice();
                return;
            }
            let answer = open_choice.or(reply).unwrap_or_else(|| {
                if spoken.is_empty() {
                    "I couldn't answer that just now. Could you try again?".into()
                } else {
                    spoken.clone()
                }
            });
            // Route once, only after completion. The first sentence may
            // already be playing when a trailing marker arrives.
            let route = if local && context::discussion(&utterance) {
                if answer.to_ascii_uppercase().contains("[WORK]") || handoff::internal_record(&answer) {
                    Route::Clarify
                } else { Route::Speak }
            } else if local && voice_decision {
                handoff::approved(&answer, &utterance)
            } else {
                handoff::resolve(&answer, &utterance, has_voice_context)
            };
            let route = match route {
                Route::Forward(task) if local && voice_decision => {
                    context::ground_approval(&read_recover(&this.dialogue.memory), &utterance, task)
                        .map_or(Route::Clarify, Route::Forward)
                }
                other => other,
            };
            let answer = match route {
                Route::Forward(task) => {
                    this.pass_to_worker(&utterance, task, &spoken);
                    return;
                }
                Route::Clarify => {
                    format!("{spoken} Which option should I use, and what should I do with it?")
                }
                Route::Speak => {
                    let answer = if literal { answer } else { phrasing::clean(&answer, &persona) };
                    without_filler(answer, &spoken, &read_recover(&this.dialogue.memory))
                }
            };
            this.dialogue.remember(&utterance, &answer);
            let rest = answer.strip_prefix(&spoken).unwrap_or_default().trim();
            if !rest.is_empty() {
                *write_recover(&this.dialogue.tail) = Some(rest.to_owned());
            }
            if !this.play_waiting_result() {
                this.hand_back_voice();
            }
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_up_sees_the_actual_reply_only_for_the_matching_request() {
        let d = Dialogue::default();
        d.remember(
            "Go ahead",
            "Sent for work, completion unconfirmed: Draft the notice",
        );
        d.record_reply("Unrelated task", "Do not include this.");
        assert!(read_recover(&d.memory)[1].text().contains("unconfirmed"));
        d.remember("What's next?", "Waiting.");
        d.record_reply("Draft the notice", "The club meets at the library.");
        let prompt =
            context::spoken_request(&read_recover(&d.memory), "Where do we meet?", "", false)
                .text();
        assert!(prompt.contains("Main Chat replied: The club meets at the library."));
        assert!(!prompt.contains("unconfirmed") && !prompt.contains("Unrelated"));
    }

    #[test]
    fn drops_only_redundant_unspoken_questions() {
        assert_eq!(
            without_filler("Thursday. What do you think?".into(), "Thursday.", &[]),
            "Thursday."
        );
        for text in [
            "What do you think?",
            "Thursday. Which time?",
            "Thursday. What about you?",
        ] {
            assert_eq!(without_filler(text.into(), text, &[]), text);
        }
    }

    #[test]
    fn skips_repeated_optional_prompts_but_keeps_new_questions_and_choices() {
        let memory = [
            line(ChatRole::User, "Let's discuss a notice."),
            line(ChatRole::Assistant, "Okay. What wording should we use?"),
        ];
        let reply = "At seven. What wording should we use for the notice?";
        assert_eq!(
            without_filler(reply.into(), "At seven.", &memory),
            "At seven."
        );
        for fresh in [
            "What wording should we use?",
            "At seven. What wording should we use, A or B?",
            "At seven. Where is it?",
        ] {
            assert_eq!(without_filler(fresh.into(), "", &memory), fresh);
        }
    }

    fn queue(d: &Dialogue, session: Option<u64>, text: &str) {
        write_recover(&d.results).push_back(Report {
            id: text.into(),
            text: text.into(),
            session,
        });
    }

    #[test]
    fn pending_replies_survive_transcription_and_drain_once_in_order() {
        let d = Dialogue::default();
        let mic = VoiceCapture::default();
        mic.mark_processing();
        queue(&d, mic.report_session(), "first");
        queue(&d, mic.report_session(), "second");
        assert!(d.next_speech(&mic).is_none());
        mic.mark_ready(false);
        d.thinking.store(true, Ordering::SeqCst);
        assert!(d.next_speech(&mic).is_none());
        d.thinking.store(false, Ordering::SeqCst);
        *write_recover(&d.tail) = Some("last sentence".into());
        for expected in ["last sentence", "first", "second"] {
            assert_eq!(d.next_speech(&mic).unwrap().1, expected);
        }
        assert!(d.next_speech(&mic).is_none());
    }

    #[test]
    fn final_report_after_silence_resumes_the_mic_unless_user_slept_or_left() {
        let d = Dialogue::default();
        let mic = VoiceCapture::default();
        mic.persistent_mic.store(true, Ordering::SeqCst);
        let session = mic.report_session();
        mic.hearing_user.store(true, Ordering::SeqCst);
        queue(&d, session, "finished");
        assert!(d.next_speech(&mic).is_none());
        mic.enter_standby(false);
        assert_eq!(d.next_speech(&mic).unwrap().1, "finished");
        mic.playback_started();
        assert!(mic.take_resume_needed());
        assert!(d.next_speech(&mic).is_none());
        mic.enter_standby(true);
        queue(&d, session, "muted");
        assert!(d.next_speech(&mic).is_none());
        assert!(mic.waiting.load(Ordering::SeqCst));
        mic.mark_ready(true);
        queue(&d, mic.report_session(), "another chat");
        mic.reset();
        assert!(d.next_speech(&mic).is_none());
    }
    #[test]
    fn ticker_keeps_two_exchanges_and_clears_when_chat_changes() {
        let d = Dialogue::default();
        for i in 1..=3 {
            d.remember(&format!("Question {i}"), "Answer");
        }
        assert_eq!(d.ticker_items()[0].0, "Question 2");
        assert_eq!(d.ticker_items()[1].0, "Question 3");
        d.reset();
        assert!(d.ticker_items().is_empty());
    }

    #[test]
    fn interrupted_user_choice_is_retained_without_dispatch() {
        let d = Dialogue::default();
        *write_recover(&d.pending_input) = Some("The compact layout, no animation.".into());
        d.interrupt_speech();
        d.interrupt_speech();
        assert_eq!(read_recover(&d.memory).len(), 2);
        assert!(read_recover(&d.memory)[0].text().contains("no animation"));
        d.reset();
        assert!(read_recover(&d.memory).is_empty());
    }

    #[test]
    fn handoff_after_spoken_preface_routes_only_a_terminal_marker() {
        let work_handoff = |answer: &str| {
            matches!(
                handoff::resolve(answer, "Check the monthly report", true),
                Route::Forward(_)
            )
        };
        for answer in [
            "[WORK]",
            "Sure, I'll check the report. [WORK]",
            "Let me check that for you. I'll use the new file.\n\n[WORK]",
            "Okay! [work].",
        ] {
            assert!(work_handoff(answer));
            for (offset, _) in answer.char_indices() {
                if let Some(chunk) = first_sentence(&answer[..offset]) {
                    assert!(!chunk.to_lowercase().contains("[work]"));
                }
            }
        }
        for answer in [
            "The token is [WORK]",
            "Explain [WORK] to me.",
            "I'll check. [WOR",
            "The marker is `[WORK]`.",
            "I'll check. [WORK] means a handoff.",
            "",
        ] {
            assert!(!work_handoff(answer));
        }
    }

    #[test]
    fn busy_history_preserves_goal_and_live_tail_without_internal_data() {
        let mut chat = vec![line(ChatRole::User, "compare the last two statements")];
        for n in 0..30 {
            chat.push(line(ChatRole::Assistant, &format!("Public step {n}.")));
            chat.push(line(ChatRole::Tool, "private payload"));
        }
        let mut last = line(ChatRole::Assistant, "Last public sentence.");
        last.parts
            .push(MessagePart::Reasoning("private reasoning".into()));
        chat.push(last);
        let mut note = line(ChatRole::Assistant, "private note");
        note.status_note = true;
        chat.push(note);
        let context = worker_context(&chat, &format!("{}current balance", "🌞".repeat(2000)));
        assert!(context.contains("compare the last two statements"));
        assert!(context.contains("Last public sentence."));
        assert!(context.ends_with("current balance"));
        assert!(!context.contains("private"));
        assert!(context.chars().count() < 2700);
    }

    #[test]
    fn progress_waits_for_the_person_and_does_not_cross_sessions() {
        let d = Dialogue::default();
        d.heard("The second report is ready.");
        assert!(d.progress_blocked());
        assert_eq!(d.caption().as_deref(), Some("The second report is ready."));
        d.reset();
        assert_eq!(d.caption(), None);
        assert!(!d.progress_blocked());
        queue(&d, None, "final");
        assert!(d.progress_blocked());
    }
    #[test]
    fn explicit_worker_changes_bypass_the_dialogue_model() {
        assert!(correction("Please change the output to CSV"));
        assert!(correction("Correction for the worker. Halve the total."));
        assert!(!correction("What did you change the format to?"));
        assert!(!correction("What is the total?"));
    }

    #[test]
    fn spoken_chunks_keep_decimal_numbers_and_hide_handoff() {
        assert_eq!(
            first_sentence("That will cost 3.25 dollars. Next"),
            Some("That will cost 3.25 dollars.")
        );
        assert_eq!(first_sentence("That will cost 3."), None);
        assert_eq!(first_sentence("[WORK] Please run this task. Next"), None);
        assert!(direct_work("Please click Save"));
        assert!(!direct_work("How long does it take to click?"));
    }
    #[test]
    fn spoken_interruption_keeps_an_unread_report_until_session_reset() {
        let d = Dialogue::default();
        *write_recover(&d.tail) = Some("stale second sentence".into());
        queue(&d, None, "Total is 32");
        d.interrupt_speech();
        assert!(read_recover(&d.tail).is_none());
        assert!(!read_recover(&d.results).is_empty());
        d.reset();
        assert!(read_recover(&d.results).is_empty());
    }

    #[test]
    fn barge_in_cancels_speech_and_session_reset_forgets_conversation() {
        let d = Dialogue::default();
        for n in 0..20 {
            d.remember("question", &format!("reply {n}"));
        }
        assert_eq!(context::automatic(&read_recover(&d.memory)).len(), 32);
        let epoch = d.epoch.subscribe();
        d.thinking.store(true, Ordering::SeqCst);
        *write_recover(&d.tail) = Some("old speech".into());
        queue(&d, None, "old result");
        d.interrupt();
        assert!(epoch.has_changed().unwrap() && !d.busy());
        assert!(read_recover(&d.tail).is_none() && read_recover(&d.results).is_empty());
        assert_eq!(d.caption().as_deref(), Some("reply 19"));
        d.reset();
        assert!(d.caption().is_none());
    }
}
