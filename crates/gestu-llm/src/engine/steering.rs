use super::*;
use tokio::sync::{Notify, oneshot};

#[derive(Debug, Default)]
struct Inbox {
    queued: VecDeque<(Uuid, Note)>,
    priority: VecDeque<Note>,
    preview: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct Note {
    text: String,
    acknowledgement: Option<String>,
}

/// A queue belongs to one conversation. IDs survive reordering and distinguish
/// duplicate messages. Notify is a wake-up hint, the inbox is authoritative.
#[derive(Debug, Clone, Default)]
pub struct SteeringQueue {
    inner: Arc<StdMutex<Inbox>>,
    changed: Arc<Notify>,
}

impl SteeringQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, message: impl Into<String>) {
        self.push(message.into(), None);
    }

    /// The voice agent has acknowledged receipt. Keep the instruction in the
    /// normal queue without asking a second model to acknowledge it again.
    pub fn enqueue_acknowledged(&self, text: String, acknowledgement: String) {
        self.push(text, Some(acknowledgement));
    }

    fn push(&self, text: String, acknowledgement: Option<String>) {
        if text.trim().is_empty() {
            return;
        }
        lock_recover(&self.inner).queued.push_back((
            Uuid::new_v4(),
            Note {
                text,
                acknowledgement,
            },
        ));
        self.changed.notify_one();
    }

    pub fn send_now(&self, id: Uuid) -> bool {
        let mut inbox = lock_recover(&self.inner);
        let Some(i) = inbox.queued.iter().position(|m| m.0 == id) else {
            return false;
        };
        let (_, text) = inbox.queued.remove(i).unwrap();
        inbox.priority.push_back(text);
        drop(inbox);
        self.changed.notify_one();
        true
    }

    pub fn remove_id(&self, id: Uuid) -> Option<String> {
        let mut inbox = lock_recover(&self.inner);
        let i = inbox.queued.iter().position(|m| m.0 == id)?;
        inbox.queued.remove(i).map(|m| m.1.text)
    }
    pub fn remove_at(&self, index: usize) -> Option<String> {
        lock_recover(&self.inner)
            .queued
            .remove(index)
            .map(|m| m.1.text)
    }
    pub fn entries(&self) -> Vec<(Uuid, String)> {
        lock_recover(&self.inner)
            .queued
            .iter()
            .map(|(id, n)| (*id, n.text.clone()))
            .collect()
    }
    pub fn snapshot(&self) -> Vec<String> {
        self.entries().into_iter().map(|m| m.1).collect()
    }
    pub fn preview(&self) -> Vec<(String, String)> {
        lock_recover(&self.inner).preview.clone()
    }
    pub(super) fn clear_preview(&self) {
        lock_recover(&self.inner).preview.clear();
    }
    pub fn has_pending(&self) -> bool {
        let inbox = lock_recover(&self.inner);
        !inbox.queued.is_empty() || !inbox.priority.is_empty() || !inbox.preview.is_empty()
    }
    pub fn drain(&self) -> Vec<String> {
        let mut inbox = lock_recover(&self.inner);
        if !inbox.priority.is_empty() {
            return inbox.priority.drain(..).map(|n| n.text).collect();
        }
        inbox.queued.drain(..).map(|m| m.1.text).collect()
    }
    pub fn clear(&self) {
        *lock_recover(&self.inner) = Inbox::default();
    }

    pub(super) async fn wait_for_priority(queue: Option<&Self>) {
        let Some(q) = queue else {
            return std::future::pending().await;
        };
        loop {
            if !lock_recover(&q.inner).priority.is_empty() {
                return;
            }
            q.changed.notified().await;
        }
    }

    async fn next(&self, shell: bool) -> Note {
        loop {
            {
                let mut inbox = lock_recover(&self.inner);
                let msg = inbox.priority.pop_front().or_else(|| {
                    if shell {
                        inbox.queued.pop_front().map(|m| m.1)
                    } else {
                        None
                    }
                });
                if let Some(msg) = msg {
                    inbox.preview.push((
                        msg.text.clone(),
                        msg.acknowledgement.clone().unwrap_or_default(),
                    ));
                    return msg;
                }
            }
            self.changed.notified().await;
        }
    }
}

pub(super) fn plain(role: ChatRole, text: String) -> ChatMessage {
    ChatMessage {
        id: Uuid::new_v4().to_string(),
        role,
        parts: vec![MessagePart::Text(text)],
        attachments: vec![],
        ui_submission: None,
        pending: false,
        fallback_service_name: None,
        status_note: false,
        responses_id: None,
        timestamp_epoch_ms: Utc::now().timestamp_millis(),
        stat: None,
        created_files: vec![],
    }
}

#[derive(Default)]
pub(super) struct Exchange {
    pub messages: Vec<ChatMessage>,
    pub input: i64,
    pub output: i64,
    pub hit: i64,
    pub miss: i64,
    pub decode_ms: f64,
}

impl ChatTurnEngine {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn during_tools(
        &self,
        queue: &SteeringQueue,
        shell: bool,
        mut finished: oneshot::Receiver<()>,
        active: &ProviderCandidate,
        history: &[ChatMessage],
        events: Option<&mpsc::UnboundedSender<TurnEvent>>,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> Vec<Exchange> {
        let mut exchanges = Vec::new();
        loop {
            let question = tokio::select! {
                biased;
                _ = &mut finished => break,
                q = queue.next(shell) => q,
            };
            let user = plain(ChatRole::User, question.text);
            let mut turn = Exchange {
                messages: vec![user.clone()],
                ..Default::default()
            };
            if question.acknowledgement.is_some() {
                // The receipt is already visible in preview and spoken locally.
                // Appending it as a worker reply would play it a second time.
                exchanges.push(turn);
                emit(
                    events,
                    TurnEvent::Status("Instruction received. Waiting for the tool…".into()),
                );
                continue;
            }
            let label = if shell {
                "PowerShell command"
            } else {
                "tool operation"
            };
            emit(
                events,
                TurnEvent::Status(format!("Replying during the {label}…")),
            );
            // Only public dialogue. No incomplete tool pairs, command arguments,
            // hidden reasoning, attachments or tools enter this short exchange.
            let mut context: Vec<_> = history
                .iter()
                .rev()
                .filter(|m| {
                    !m.status_note && matches!(m.role, ChatRole::User | ChatRole::Assistant)
                })
                .filter_map(|m| {
                    let text = m.text();
                    (!text.trim().is_empty())
                        .then(|| plain(m.role.clone(), text.chars().take(1200).collect()))
                })
                .take(6)
                .collect();
            context.reverse();
            for (question, answer) in queue
                .preview()
                .into_iter()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                if !answer.is_empty() {
                    context.push(plain(ChatRole::User, question));
                    context.push(plain(ChatRole::Assistant, answer));
                }
            }
            context.push(user);
            let prompt = format!(
                "You are Gestu. A {label} is pending. You cannot see its result yet. Give a brief direct answer to the latest message while work continues. For instructions, acknowledge the correction for the next step. Never claim you ran, stopped or changed anything. No tools or hidden reasoning."
            );
            let mut candidate = active.clone();
            candidate.credentials.thinking_effort = "off".into();
            let trial = if active.credentials.is_free_managed_route {
                self.free_cloud
                    .as_ref()
                    .and_then(|f| f.reserve_reply().ok())
            } else {
                None
            };
            let mut answer = String::new();
            let limit = Duration::from_secs(12);
            let mut index = 0;
            if (!active.credentials.is_free_managed_route || trial.is_some())
                && let Ok(Ok((resp, elapsed))) = tokio::time::timeout(
                    limit,
                    self.call_with_fallback(
                        std::slice::from_ref(&candidate),
                        &mut index,
                        &context,
                        Some(&prompt),
                        &[],
                        None,
                        Some(limit),
                        false,
                        None,
                        cancel,
                    ),
                )
                .await
            {
                turn.input = resp.usage.input_tokens.unwrap_or_default().max(0);
                turn.output = resp.usage.output_tokens.unwrap_or_default().max(0);
                turn.hit = resp.usage.cache_hit_tokens.unwrap_or_default().max(0);
                turn.miss = resp.usage.cache_miss_tokens.unwrap_or_default().max(0);
                turn.decode_ms = elapsed.as_secs_f64() * 1000.;
                if let Some(quota) = &resp.updated_quota
                    && let Some(pro) = &self.pro
                {
                    pro.update_quota_from_response(active.credentials.is_free_managed_route, quota);
                }
                if active.credentials.is_free_managed_route
                    && let Some(free) = &self.free_cloud
                {
                    free.adopt_quota(
                        resp.updated_quota.as_ref(),
                        turn.output,
                        Utc::now().timestamp_millis(),
                    );
                }
                if resp.tool_calls.is_empty()
                    && !resp.text.trim().is_empty()
                    && trial.is_none_or(|r| r.complete().is_ok())
                {
                    answer = resp.text;
                    turn.messages
                        .push(plain(ChatRole::Assistant, answer.clone()));
                }
            }
            if let Some(last) = lock_recover(&queue.inner).preview.last_mut() {
                last.1 = answer.clone();
            }
            let status = if answer.is_empty() {
                "Will answer after the operation finishes.".into()
            } else {
                format!("Waiting for the {label}…")
            };
            emit(events, TurnEvent::Status(status));
            exchanges.push(turn);
        }
        exchanges
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::service_by_id;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn force_preserves_unselected_chips_and_stale_ids_do_nothing() {
        let q = SteeringQueue::new();
        q.enqueue("first");
        q.enqueue("second");
        let id = q.entries()[1].0;
        assert!(q.send_now(id));
        SteeringQueue::wait_for_priority(Some(&q)).await;
        assert_eq!(q.drain(), ["second"]);
        assert!(!q.send_now(id));
        assert_eq!(q.snapshot(), ["first"]);
        assert_eq!(q.next(true).await.text, "first");
        assert!(q.has_pending());
        q.clear();
        assert!(!q.has_pending());
    }

    #[tokio::test]
    async fn voice_receipt_survives_priority_and_is_consumed_once() {
        let q = SteeringQueue::new();
        q.enqueue("typed");
        q.enqueue_acknowledged("new format".into(), "Got it.".into());
        assert!(q.send_now(q.entries()[1].0));
        let note = q.next(false).await;
        assert_eq!(note.text, "new format");
        assert_eq!(note.acknowledgement.as_deref(), Some("Got it."));
        assert_eq!(q.preview(), [("new format".into(), "Got it.".into())]);
        assert_eq!(q.drain(), ["typed"]);
        assert!(q.drain().is_empty());
    }

    struct Shell(SteeringQueue);
    impl ToolExecutor for Shell {
        fn tool_schemas(&self) -> Vec<ToolSchema> {
            vec![ToolSchema {
                name: "execute_shell_command".into(),
                description: "shell".into(),
                parameters: json!({"type":"object","properties":{}}),
            }]
        }
        fn is_write_tool(&self, _: &str) -> bool {
            true
        }
        fn execute_tool<'a>(
            &'a self,
            call: &'a ToolCallRecord,
        ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
            Box::pin(async move {
                self.0.enqueue("What is happening?");
                // The command cannot finish until the user has received a reply.
                loop {
                    if self.0.preview().iter().any(|(_, s)| s == "Still working.") {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                ToolExecutionOutput {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    succeeded: true,
                    content: "real shell result".into(),
                    duration_ms: 42,
                }
            })
        }
    }
    #[tokio::test]
    async fn concurrent_reply_precedes_shell_completion_and_keeps_tool_pair_intact() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for step in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 65536];
                let len = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..len]);
                if step == 1 {
                    assert!(req.contains("What is happening?"));
                    assert!(!req.contains("execute_shell_command"));
                }
                if step == 2 {
                    assert!(req.contains("real shell result") && req.contains("Still working."));
                }
                let (delta, finish) = match step {
                    0 => (
                        json!({"tool_calls":[{"index":0,"id":"cmd1","type":"function","function":{"name":"execute_shell_command","arguments":"{}"}}]}),
                        "tool_calls",
                    ),
                    1 => (json!({"content":"Still working."}), "stop"),
                    _ => (json!({"content":"Task complete."}), "stop"),
                };
                let body = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"delta":delta}]}),
                    json!({"choices":[{"finish_reason":finish}]})
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let shell = Shell(SteeringQueue::new());
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let candidate = ProviderCandidate {
            instance_id: "demo".into(),
            service: service_by_id("openai-compatible"),
            credentials: ServiceCredentials {
                api_key: "sk-test".into(),
                base_url: format!("http://{addr}"),
                model_id: "test".into(),
                ..Default::default()
            },
            fallback_display_name: None,
        };
        let params = TurnParams {
            candidates: vec![candidate],
            history: vec![plain(ChatRole::User, "Start work".into())],
            system_prompt: None,
            request_timeout: None,
            allow_tools: true,
        };
        let messages = tokio::time::timeout(
            Duration::from_secs(5),
            engine.run_turn_with_options(
                params,
                Some(&shell),
                None,
                None,
                TurnOptions {
                    steering_queue: Some(&shell.0),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        server.await.unwrap();
        assert_eq!(messages.len(), 6);
        assert_eq!(messages[2].role, ChatRole::Tool);
        assert_eq!(messages[3].text(), "What is happening?");
        assert_eq!(messages[4].text(), "Still working.");
        assert_eq!(messages[5].text(), "Task complete.");
        assert!(!shell.0.has_pending());
    }
}

#[cfg(test)]
#[tokio::test]
async fn send_now_interrupts_a_stalled_stream_before_any_dispatch() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let queue = SteeringQueue::new();
    let q = queue.clone();
    let server = tokio::spawn(async move {
        let (mut stalled, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 8192];
        assert!(
            stalled.read(&mut buf).await.unwrap() > 0,
            "missing initial request"
        );
        q.enqueue("Updated priority");
        assert!(q.send_now(q.entries()[0].0));
        let (mut retry, _) = listener.accept().await.unwrap();
        let len = retry.read(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf[..len]).contains("Updated priority"));
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"Revised\"}}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        retry.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    });
    let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
    let params = TurnParams {
        candidates: vec![ProviderCandidate {
            instance_id: "force".into(),
            service: crate::catalog::service_by_id("openai-compatible"),
            credentials: ServiceCredentials {
                api_key: "sk-loopback".into(),
                base_url: format!("http://{addr}"),
                model_id: "demo".into(),
                ..Default::default()
            },
            fallback_display_name: None,
        }],
        history: vec![plain(ChatRole::User, "Original".into())],
        system_prompt: None,
        request_timeout: None,
        allow_tools: false,
    };
    let messages = tokio::time::timeout(
        Duration::from_secs(4),
        engine.run_turn_with_options(
            params,
            None,
            None,
            None,
            TurnOptions {
                steering_queue: Some(&queue),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    server.await.unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1].text(), "Updated priority");
    assert_eq!(messages[2].text(), "Revised");
}
