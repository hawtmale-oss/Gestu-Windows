pub mod adapters;
pub mod catalog;
pub mod compaction;
pub mod control;
pub mod direct;
pub mod documents;
pub mod dsml;
pub mod engine;
pub mod local_engines;
pub mod local_llama;
pub mod local_models;
pub mod messages;
mod model_fit;
pub mod pricing;
pub mod pro;
pub mod prompt;
pub mod prompt_ui;
mod runtime_memory;
pub mod sse;
pub mod stream;
pub mod subscription_auth;
pub mod trace_log;
pub mod wire_tap;

pub use gestu_model_fit::{HardwareAdvisor, HardwareTier};

/// Recover-on-poison lock (mirror of gestu-storage `db::lock_recover`): a
/// panicking holder must not permanently wedge later callers — `into_inner()`
/// hands the next caller the guard instead.
pub(crate) fn lock_recover<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

pub(crate) fn read_recover<T>(r: &std::sync::RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match r.read() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

pub(crate) fn write_recover<T>(r: &std::sync::RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    match r.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gestu_crypto::{InMemorySettings, SettingsStore};
    use gestu_storage::models::{ChatMessage, ChatRole, MessagePart, ToolCallRecord};
    use gestu_storage::settings::AppSettings;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::catalog::{all_services, resolve_url, service_by_id, should_use_responses};
    use crate::engine::{
        ChatTurnEngine, ProviderCandidate, ToolExecutionOutput, ToolExecutor, TurnEvent, TurnParams,
    };
    use crate::messages::{
        OpenAIMessage, build_anthropic_messages, build_gemini_contents, sanitize_tool_messages,
    };
    use crate::pro::{ProKeyProvisioner, ProManager};
    use crate::prompt::{
        ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant,
        build_chat_system_prompt,
    };
    use crate::sse::SseDecoder;
    use crate::stream::{ServiceCredentials, ToolSchema};

    async fn spawn_http_sequence(responses: Vec<String>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for body in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn catalog_contains_all_32_providers_and_resolves_urls() {
        let services = all_services();
        assert_eq!(services.len(), 32);
        assert_eq!(services[0].id, "atlascloud");
        assert_eq!(services[30].id, "litert");

        let meta = service_by_id("meta");
        let managed = ServiceCredentials {
            base_url: "https://api.gestu.ca/v1".to_string(),
            is_managed_route: true,
            ..Default::default()
        };
        assert!(!should_use_responses(&meta, &managed));
        assert_eq!(
            resolve_url(&meta, &managed, meta.chat_url),
            "https://api.gestu.ca/v1/chat/completions"
        );
    }

    #[test]
    fn sse_decoder_handles_crlf_comments_multiline_and_flush() {
        let mut dec = SseDecoder::new();
        assert!(dec.feed(": keep-alive\r").is_none());
        assert!(dec.feed("event: delta\r").is_none());
        assert!(dec.feed("data: {\"a\": 1}\r").is_none());
        assert!(dec.feed("data:  indented").is_none());
        let ev = dec.feed("").expect("blank line dispatches");
        assert_eq!(ev.event.as_deref(), Some("delta"));
        assert_eq!(ev.data, "{\"a\": 1}\n indented");

        assert!(dec.feed("data: trailing").is_none());
        let flushed = dec.flush().expect("flush dispatches pending data");
        assert_eq!(flushed.data, "trailing");
        assert!(dec.flush().is_none());
    }

    #[test]
    fn sanitize_tool_messages_folds_unanswered_or_traceless_turns() {
        let msgs = vec![
            OpenAIMessage {
                role: "user".to_string(),
                content: Some(serde_json::json!("run check")),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
            OpenAIMessage {
                role: "assistant".to_string(),
                content: Some(serde_json::json!("checking")),
                tool_calls: Some(vec![crate::messages::OpenAIToolCall {
                    id: "call_1".to_string(),
                    kind: "function".to_string(),
                    function: crate::messages::OpenAIFunctionCall {
                        name: "fs_list".to_string(),
                        arguments: "{}".to_string(),
                    },
                    responses_reasoning_items: None,
                }]),
                tool_call_id: None,
                reasoning_content: None,
            },
            OpenAIMessage {
                role: "tool".to_string(),
                content: Some(serde_json::json!("ok.txt")),
                tool_calls: None,
                tool_call_id: Some("call_1".to_string()),
                reasoning_content: None,
            },
            OpenAIMessage {
                role: "user".to_string(),
                content: Some(serde_json::json!("next")),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
        ];

        let sanitized = sanitize_tool_messages(&msgs, true);
        // Should demote assistant + fold tool reply into user note rather than sending bare call_1 without reasoning.
        assert_eq!(sanitized.len(), 4);
        assert!(sanitized[1].tool_calls.is_none());
        assert_eq!(sanitized[2].role, "user");
        assert!(
            sanitized[2]
                .content
                .as_ref()
                .unwrap()
                .as_str()
                .unwrap()
                .contains("fs_list: ok.txt")
        );
    }

    #[test]
    fn anthropic_and_gemini_message_normalization() {
        let msgs = vec![
            ChatMessage {
                id: "1".into(),
                role: ChatRole::Assistant,
                parts: vec![MessagePart::Text("Hello".into())],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 1,
                stat: None,
                created_files: vec![],
            },
            ChatMessage {
                id: "2".into(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text("Hi".into())],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 2,
                stat: None,
                created_files: vec![],
            },
        ];
        let ant = build_anthropic_messages(&msgs);
        assert_eq!(ant[0].role, "user");
        assert_eq!(
            ant[0].content,
            serde_json::json!("(The conversation so far.)")
        );

        let gem = build_gemini_contents(&msgs);
        assert_eq!(gem.last().unwrap().role, "user");
    }

    #[test]
    fn prompt_builder_keeps_prefix_before_context_and_notes_last() {
        let rt = ChatPromptRuntimeContext {
            platform: "Windows".into(),
            model_id: "deepseek-flash".into(),
            provider_name: "DeepSeek".into(),
        };
        let prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu.",
            has_tools: true,
            memory_enabled: true,
            scheduling_enabled: true,
            on_managed_route: true,
            pinned_notes: Some("Remember deadline"),
            runtime: Some(&rt),
            ..Default::default()
        });
        let idx_identity = prompt.find("## Identity & Disclosure").unwrap();
        let idx_ctx = prompt.find("## Context").unwrap();
        let idx_notes = prompt.find("## Pinned Notes").unwrap();
        assert!(idx_identity < idx_ctx);
        assert!(idx_ctx < idx_notes);
    }

    #[tokio::test]
    async fn streams_all_four_wire_adapters() {
        // 1. OpenAI Chat Completions SSE
        let chat_sse = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"world\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        let url1 = spawn_http_sequence(vec![chat_sse.to_string()]).await;
        let client = reqwest::Client::new();
        let res1 = crate::adapters::stream_chat(
            &client,
            crate::adapters::StreamRequest {
                service: &service_by_id("openai-compatible"),
                credentials: &ServiceCredentials {
                    base_url: url1,
                    model_id: "test".into(),
                    ..Default::default()
                },
                messages: &[],
                system_prompt: None,
                tools: &[],
                previous_response_id: None,
                request_timeout: None,
            },
            None,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(res1.text, "Hello world");
        assert_eq!(res1.reasoning.as_deref(), Some("think"));

        // 2. OpenAI Responses SSE
        let resp_sse = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_123\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"RespOK\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_123\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\n"
        );
        let url2 = spawn_http_sequence(vec![resp_sse.to_string()]).await;
        let res2 = crate::adapters::stream_chat(
            &client,
            crate::adapters::StreamRequest {
                service: &service_by_id("openai"),
                credentials: &ServiceCredentials {
                    api_key: "sk-test".into(),
                    base_url: url2,
                    model_id: "gpt-6-astra".into(),
                    ..Default::default()
                },
                messages: &[],
                system_prompt: None,
                tools: &[],
                previous_response_id: None,
                request_timeout: None,
            },
            None,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(res2.text, "RespOK");
        assert_eq!(res2.responses_id.as_deref(), Some("resp_123"));

        // 3. Anthropic SSE
        let ant_sse = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ClaudeOK\"}}\n\n"
        );
        let url3 = spawn_http_sequence(vec![ant_sse.to_string()]).await;
        let res3 = crate::adapters::stream_chat(
            &client,
            crate::adapters::StreamRequest {
                service: &service_by_id("anthropic"),
                credentials: &ServiceCredentials {
                    api_key: "sk-ant".into(),
                    base_url: url3,
                    model_id: "claude-opus-5-5".into(),
                    ..Default::default()
                },
                messages: &[],
                system_prompt: None,
                tools: &[],
                previous_response_id: None,
                request_timeout: None,
            },
            None,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(res3.text, "ClaudeOK");
        assert_eq!(res3.reasoning.as_deref(), Some("hmm"));

        // 4. Gemini SSE
        let gem_sse = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"GemOK\"}]}}],\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":2}}\n\n"
        );
        let url4 = spawn_http_sequence(vec![gem_sse.to_string()]).await;
        let res4 = crate::adapters::stream_chat(
            &client,
            crate::adapters::StreamRequest {
                service: &service_by_id("gemini"),
                credentials: &ServiceCredentials {
                    api_key: "AIza-test".into(),
                    base_url: url4,
                    model_id: "gemini-4-hydrogen".into(),
                    ..Default::default()
                },
                messages: &[],
                system_prompt: None,
                tools: &[],
                previous_response_id: None,
                request_timeout: None,
            },
            None,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(res4.text, "GemOK");
        assert_eq!(res4.usage.output_tokens, Some(2));
    }

    #[tokio::test]
    async fn engine_aborts_on_post_token_failure_and_falls_back_pre_token() {
        // Primary fails pre-token (401), fallback succeeds.
        let url_fail = spawn_http_sequence(vec![
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain\r\n\r\nbad".to_string(),
        ])
        .await;
        let url_ok = spawn_http_sequence(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"FallbackWin\"}}]}\n\ndata: [DONE]\n\n".to_string(),
        ])
        .await;

        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let res = engine
            .run_turn(
                TurnParams {
                    candidates: vec![
                        ProviderCandidate {
                            instance_id: "p1".into(),
                            service: service_by_id("openai-compatible"),
                            credentials: ServiceCredentials {
                                base_url: url_fail,
                                model_id: "m1".into(),
                                ..Default::default()
                            },
                            fallback_display_name: None,
                        },
                        ProviderCandidate {
                            instance_id: "p2".into(),
                            service: service_by_id("openai-compatible"),
                            credentials: ServiceCredentials {
                                base_url: url_ok,
                                model_id: "m2".into(),
                                ..Default::default()
                            },
                            fallback_display_name: Some("Backup".into()),
                        },
                    ],
                    history: vec![],
                    system_prompt: None,
                    request_timeout: None,
                    allow_tools: false,
                },
                None,
                Some(&tx),
                None,
            )
            .await
            .unwrap();
        assert_eq!(res.last().unwrap().text(), "FallbackWin");

        // Post-first-token stream interruption must NOT fall back to candidate 2.
        let url_partial_fail = spawn_http_sequence(vec![concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Partial\"}}\n\n",
            "data: {\"type\":\"error\",\"error\":{\"message\":\"mid-stream disconnect\"}}\n\n"
        ).to_string()])
        .await;
        let url_never_called = spawn_http_sequence(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"ShouldNotRun\"}}]}\n\ndata: [DONE]\n\n".to_string(),
        ])
        .await;
        let engine2 = ChatTurnEngine::new(reqwest::Client::new(), None);
        let res2 = engine2
            .run_turn(
                TurnParams {
                    candidates: vec![
                        ProviderCandidate {
                            instance_id: "p1".into(),
                            service: service_by_id("anthropic"),
                            credentials: ServiceCredentials {
                                api_key: "sk-ant".into(),
                                base_url: url_partial_fail,
                                model_id: "c".into(),
                                ..Default::default()
                            },
                            fallback_display_name: None,
                        },
                        ProviderCandidate {
                            instance_id: "p2".into(),
                            service: service_by_id("openai-compatible"),
                            credentials: ServiceCredentials {
                                base_url: url_never_called,
                                model_id: "m2".into(),
                                ..Default::default()
                            },
                            fallback_display_name: Some("Backup".into()),
                        },
                    ],
                    history: vec![],
                    system_prompt: None,
                    request_timeout: None,
                    allow_tools: false,
                },
                None,
                None,
                None,
            )
            .await;
        assert!(res2.is_err());
        assert!(
            res2.unwrap_err()
                .to_string()
                .contains("mid-stream disconnect")
        );
    }

    /// Check the actual provider payload, not just the in-memory message list.
    /// This is a transport test with a scripted response, not a reasoning score.
    #[tokio::test]
    async fn harness_correction_survives_long_chat_on_wire() {
        use std::time::Duration;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0; 4096];
            let body = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0 && bytes.len() < 512 * 1024);
                bytes.extend_from_slice(&chunk[..n]);
                let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&bytes[..i]).to_ascii_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length:"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                if bytes.len() >= i + 4 + len {
                    break serde_json::from_slice::<serde_json::Value>(&bytes[i + 4..i + 4 + len])
                        .unwrap();
                }
            };
            let reply = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Red by $1\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            body
        });
        let mut history = Vec::new();
        let mut push = |role, text: String| {
            history.push(ChatMessage {
                id: history.len().to_string(),
                role,
                parts: vec![MessagePart::Text(text)],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 1_700_000_000_000,
                stat: None,
                created_files: vec![],
            });
        };
        push(
            ChatRole::User,
            "List blue $12 and red $8 in two bullets.".into(),
        );
        push(ChatRole::Assistant, "- Blue $12\n- Red $8".into());
        for i in 0..40 {
            push(
                ChatRole::User,
                format!("Record note {i}: {}", "sample ".repeat(30)),
            );
            push(ChatRole::Assistant, format!("Recorded note {i}."));
        }
        push(
            ChatRole::User,
            "Correction: red $11. Which is cheaper and by how much?".into(),
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let engine = ChatTurnEngine::new(client, None);
        let result = engine
            .run_turn(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "fixture".into(),
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            base_url: url,
                            model_id: "scripted-v1".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history,
                    system_prompt: None,
                    request_timeout: Some(Duration::from_secs(5)),
                    allow_tools: false,
                },
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let body = server.await.unwrap();
        let users: Vec<_> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "user")
            .map(|m| m["content"].to_string())
            .collect();
        assert_eq!(users.len(), 42);
        assert!(users[0].contains("blue $12 and red $8"));
        assert!(users[41].contains("red $11"));
        assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
        assert_eq!(result.last().unwrap().text(), "Red by $1");
    }

    struct CountingWriteExecutor(AtomicUsize);

    impl ToolExecutor for CountingWriteExecutor {
        fn tool_schemas(&self) -> Vec<ToolSchema> {
            vec![ToolSchema {
                name: "fs_write".into(),
                description: "write".into(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            }]
        }
        fn is_write_tool(&self, name: &str) -> bool {
            name == "fs_write"
        }
        fn execute_tool<'a>(
            &'a self,
            call: &'a ToolCallRecord,
        ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                ToolExecutionOutput {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: "{\"ok\":true}".to_string(),
                    succeeded: true,
                    duration_ms: 1,
                }
            })
        }
    }

    #[tokio::test]
    async fn engine_dedups_repeated_write_tool_and_stops_at_batch_limit() {
        let tool_chunk = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"fs_write\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}]}\n\ndata: [DONE]\n\n".to_string();
        let url =
            spawn_http_sequence(vec![tool_chunk.clone(), tool_chunk.clone(), tool_chunk]).await;
        let exec = CountingWriteExecutor(AtomicUsize::new(0));
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let history = engine
            .run_turn(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "p1".into(),
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            base_url: url,
                            model_id: "m".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history: vec![],
                    system_prompt: None,
                    request_timeout: None,
                    allow_tools: true,
                },
                Some(&exec),
                Some(&tx),
                None,
            )
            .await
            .unwrap();

        // Only 1 actual execution happened despite 3 identical requests (2nd reused ledger, 3rd hit repeat=3 guard).
        assert_eq!(exec.0.load(Ordering::SeqCst), 1);
        assert!(history.last().unwrap().status_note);
        let mut saw_completed = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, TurnEvent::Completed { .. }) {
                saw_completed = true;
            }
        }
        assert!(saw_completed);
    }

    #[tokio::test]
    async fn pro_manager_claims_and_fails_closed_on_revocation() {
        let claim_resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true,\"virtualKey\":\"msk_live\",\"licenceToken\":\"GESTU2.tok.sig\",\"plan\":\"pro\",\"quotaUsed\":10,\"quotaLimit\":1000}";
        let revoked_resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":false,\"reason\":\"revoked\",\"message\":\"Refunded\"}";
        let base =
            spawn_http_sequence(vec![claim_resp.to_string(), revoked_resp.to_string()]).await;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &base, &base);
        let pro = ProManager::new(settings, prov);

        let now = 1_700_000_000_000i64;
        let msg = pro
            .redeem("GESTU-AAAAA-BBBBB-CCCCC-DDDDD", now)
            .await
            .unwrap();
        assert!(msg.contains("PRO"));
        assert!(pro.is_pro_features_unlocked(now));
        assert_eq!(pro.virtual_key(), "msk_live");

        // Refresh returns revoked -> fails closed!
        let err = pro.refresh(false, now + 1000).await.unwrap_err();
        assert!(err.contains("Refunded"));
        assert!(!pro.is_pro_features_unlocked(now + 1000));
        assert!(pro.virtual_key().is_empty());
    }

    #[tokio::test]
    async fn pro_manager_enforces_canceled_expiry_past_due_grace_and_expired_refresh() {
        use crate::catalog::service_by_id;
        use crate::pro::{MILLIS_PER_DAY, ProFeature, ProPlan};

        let now = 1_766_000_000_000i64;
        let period_end = now + MILLIS_PER_DAY;
        let grace_end = period_end + 7 * MILLIS_PER_DAY;
        let meta = service_by_id("meta");

        // 1. Canceled subscription returns periodEnd + a +7d notAfter; client must strictly
        //    relock at periodEnd (never granting grace to canceled), then refresh -> expired.
        let canceled_claim = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            serde_json::json!({
                "ok": true,
                "virtualKey": "msk_canceled_live",
                "licenceToken": "GESTU2.canceled.sig",
                "plan": "pro",
                "status": "canceled",
                "expiresAt": period_end,
                "periodEnd": period_end,
                "notAfter": grace_end,
                "quotaUsed": 10,
                "quotaLimit": 1000
            })
        );
        let expired_refresh = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":false,\"reason\":\"expired\",\"message\":\"Licence and grace period have expired.\"}".to_string();
        let past_due_claim = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            serde_json::json!({
                "ok": true,
                "virtualKey": "msk_grace_live",
                "licenceToken": "GESTU2.grace.sig",
                "plan": "pro",
                "status": "past_due",
                "expiresAt": period_end,
                "periodEnd": period_end,
                "notAfter": grace_end,
                "quotaUsed": 5,
                "quotaLimit": 1000
            })
        );
        let already_expired_canceled = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            serde_json::json!({
                "ok": true,
                "virtualKey": "msk_stale_should_not_store",
                "licenceToken": "GESTU2.stale.sig",
                "plan": "pro",
                "status": "canceled",
                "expiresAt": now - 1000,
                "periodEnd": now - 1000,
                "notAfter": now + 6 * MILLIS_PER_DAY
            })
        );
        let base = spawn_http_sequence(vec![
            canceled_claim,
            expired_refresh,
            past_due_claim,
            already_expired_canceled,
        ])
        .await;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &base, &base);
        let pro = ProManager::new(settings, prov);

        pro.redeem("GESTU-AAAAA-BBBBB-CCCCC-DDDDD", now)
            .await
            .unwrap();
        // Before period_end: active and routes to managed cloud
        assert!(pro.is_pro_features_unlocked(period_end - 1));
        assert!(!pro.is_feature_locked(ProFeature::MemoryManagement, period_end - 1));
        assert_eq!(pro.virtual_key_at(period_end - 1), "msk_canceled_live");
        assert!(
            pro.managed_base_url_for_service_at(&meta, period_end - 1)
                .is_some()
        );

        // At period_end (even while offline and inside +7d notAfter): relocks immediately!
        assert!(!pro.is_pro_features_unlocked(period_end));
        assert!(pro.is_feature_locked(ProFeature::MemoryManagement, period_end));
        assert_eq!(pro.effective_plan(period_end), ProPlan::Free);
        assert_eq!(pro.entitlement_at(period_end).status, "expired");
        assert!(pro.virtual_key_at(period_end).is_empty());
        assert!(
            pro.managed_base_url_for_service_at(&meta, period_end)
                .is_none()
        );
        assert!(pro.has_stored_licence_token());

        // Refresh returns expired -> marks expired, wipes virtual key, keeps seat token for renewal/release
        let err = pro.refresh(true, period_end + 1000).await.unwrap_err();
        assert!(err.contains("expired"));
        assert!(!pro.entitlement_at(period_end + 1000).allowed);
        assert_eq!(pro.entitlement_at(period_end + 1000).status, "expired");
        assert!(pro.virtual_key_at(period_end + 1000).is_empty());
        assert!(pro.has_stored_licence_token());

        // 2. past_due claim honors notAfter grace until grace_end, then relocks
        pro.redeem("GESTU-EEEEE-FFFFF-GGGGG-HHHHH", now)
            .await
            .unwrap();
        assert!(pro.is_pro_features_unlocked(period_end + 3 * MILLIS_PER_DAY));
        assert_eq!(
            pro.virtual_key_at(period_end + 3 * MILLIS_PER_DAY),
            "msk_grace_live"
        );
        assert!(
            pro.managed_base_url_for_service_at(&meta, period_end + 3 * MILLIS_PER_DAY)
                .is_some()
        );
        assert!(!pro.is_pro_features_unlocked(grace_end));
        assert!(pro.is_feature_locked(ProFeature::MemoryManagement, grace_end));
        assert!(pro.virtual_key_at(grace_end).is_empty());
        assert!(
            pro.managed_base_url_for_service_at(&meta, grace_end)
                .is_none()
        );

        // 3. Even if an older server returns ok=true for a canceled licence past periodEnd,
        //    redeem fails closed and never persists a usable virtual key.
        let err = pro
            .redeem("GESTU-JJJJJ-KKKKK-LLLLL-MMMMM", now)
            .await
            .unwrap_err();
        assert!(err.contains("expired"));
        assert!(!pro.is_pro_features_unlocked(now));
        assert!(pro.virtual_key_at(now).is_empty());
    }

    #[tokio::test]
    async fn redeem_and_refresh_accept_both_not_after_and_not_after_camel_keys() {
        use crate::pro::{MILLIS_PER_DAY, ProPlan};

        let now = 1_766_000_000_000i64;
        let period_end = now + 30 * MILLIS_PER_DAY;
        let grace_end = period_end + 7 * MILLIS_PER_DAY;

        // Matches live gestu-entitlement-service responses, which emit both `not_after` and
        // `notAfter` alongside legacy snake_case aliases.
        let claim_both_active = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            serde_json::json!({
                "ok": true,
                "virtualKey": "msk_dual_active",
                "proxyBaseUrl": "https://api.gestu.ca/v1",
                "expiresAt": period_end,
                "licenceToken": "GESTU2.dual.active.sig",
                "licenceId": "lic_dual_active",
                "plan": "gestu_pro_yearly",
                "status": "active",
                "periodEnd": period_end,
                "licence_key": "GESTU2.dual.active.sig",
                "licence_id": "lic_dual_active",
                "not_after": grace_end,
                "notAfter": grace_end,
                "current_period_end": period_end,
                "quotaUsed": 0,
                "quotaLimit": 1500000
            })
        );
        let refresh_both_grace = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            serde_json::json!({
                "ok": true,
                "virtualKey": "msk_dual_grace",
                "proxyBaseUrl": "https://api.gestu.ca/v1",
                "expiresAt": period_end,
                "licenceToken": "GESTU2.dual.grace.sig",
                "licenceId": "lic_dual_active",
                "plan": "gestu_pro_yearly",
                "status": "past_due",
                "periodEnd": period_end,
                "licence_key": "GESTU2.dual.grace.sig",
                "licence_id": "lic_dual_active",
                "not_after": grace_end,
                "notAfter": grace_end,
                "current_period_end": period_end
            })
        );
        let claim_snake_only_grace = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            serde_json::json!({
                "ok": true,
                "virtualKey": "msk_snake_grace",
                "proxyBaseUrl": "https://api.gestu.ca/v1",
                "expiresAt": period_end,
                "licenceToken": "GESTU2.snake.grace.sig",
                "licenceId": "lic_snake_grace",
                "plan": "gestu_pro_yearly",
                "status": "past_due",
                "periodEnd": period_end,
                "not_after": grace_end
            })
        );

        let base = spawn_http_sequence(vec![
            claim_both_active,
            refresh_both_grace,
            claim_snake_only_grace,
        ])
        .await;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &base, &base);
        let pro = ProManager::new(settings, prov);

        let msg = pro
            .redeem("GESTU-AAAAA-BBBBB-CCCCC-DDDDD", now)
            .await
            .expect("claim with both not_after and notAfter must succeed");
        assert!(msg.contains("GESTU_PRO_YEARLY"));
        let ent = pro.entitlement_at(now);
        assert!(ent.allowed);
        assert_eq!(ent.plan, ProPlan::Pro);
        assert_eq!(ent.grace_period_ends_at_epoch_ms, None);

        pro.refresh(true, now)
            .await
            .expect("refresh with both not_after and notAfter must succeed");
        let refreshed = pro.entitlement_at(now);
        assert!(refreshed.allowed);
        assert_eq!(refreshed.plan, ProPlan::Pro);
        assert_eq!(refreshed.grace_period_ends_at_epoch_ms, Some(grace_end));

        pro.redeem("GESTU-EEEEE-FFFFF-GGGGG-HHHHH", now)
            .await
            .expect("claim with snake_case-only not_after must succeed");
        let snake_ent = pro.entitlement_at(now);
        assert!(snake_ent.allowed);
        assert_eq!(snake_ent.plan, ProPlan::Pro);
        assert_eq!(snake_ent.grace_period_ends_at_epoch_ms, Some(grace_end));
    }

    #[tokio::test]
    async fn total_privacy_blocks_remote_candidates_and_pro_provisioning() {
        use crate::engine::{
            SteerDelivery, SteeringQueue, TurnOptions, is_candidate_allowed_in_total_privacy,
            is_loopback_url, steer_delivery_for,
        };
        use crate::pro::{FreeManagedCloudManager, FreeManagedCloudPhase};
        use crate::stream::LlmError;

        assert!(is_loopback_url("http://127.0.0.1:8089/v1"));
        assert!(is_loopback_url("http://localhost:11434/v1"));
        assert!(is_loopback_url("http://[::1]:8080"));
        assert!(!is_loopback_url("https://api.openai.com/v1"));
        assert!(!is_loopback_url("https://127.0.0.1.evil.com/v1"));
        assert!(!is_loopback_url("file:///C:/Windows"));

        let remote_cand = ProviderCandidate {
            instance_id: "oai".into(),
            service: service_by_id("openai"),
            credentials: ServiceCredentials {
                api_key: "sk-test".into(),
                model_id: "gpt-5".into(),
                ..Default::default()
            },
            fallback_display_name: None,
        };
        let local_cand = ProviderCandidate {
            instance_id: "local".into(),
            service: service_by_id("litert"),
            credentials: ServiceCredentials::default(),
            fallback_display_name: None,
        };
        let local_remote_url_cand = ProviderCandidate {
            instance_id: "local-remote".into(),
            service: service_by_id("litert"),
            credentials: ServiceCredentials {
                base_url: "https://remote-llama.example.com".into(),
                ..Default::default()
            },
            fallback_display_name: None,
        };
        assert!(!is_candidate_allowed_in_total_privacy(&remote_cand));
        assert!(is_candidate_allowed_in_total_privacy(&local_cand));
        assert!(!is_candidate_allowed_in_total_privacy(
            &local_remote_url_cand
        ));

        // On-device candidate backed by LocalLlamaEngine with a non-loopback external_server_url
        // must also be blocked under Total Privacy Mode.
        let remote_ext_local = Arc::new(crate::local_llama::LocalLlamaEngine::new(
            reqwest::Client::new(),
            crate::local_llama::LlamaLaunchConfig {
                external_server_url: "https://remote-llama.example.com".into(),
                ..Default::default()
            },
        ));
        let engine_remote_ext = ChatTurnEngine::new(reqwest::Client::new(), None)
            .with_local_llama(remote_ext_local)
            .with_total_privacy(true);
        let err_ext = engine_remote_ext
            .run_turn(
                TurnParams {
                    candidates: vec![local_cand.clone()],
                    history: vec![],
                    system_prompt: None,
                    request_timeout: None,
                    allow_tools: false,
                },
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_ext, LlmError::TotalPrivacyBlocked(_)));

        // ChatTurnEngine hard-blocks remote candidate under Total Privacy Mode.
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None).with_total_privacy(true);
        let err = engine
            .run_turn(
                TurnParams {
                    candidates: vec![remote_cand],
                    history: vec![],
                    system_prompt: None,
                    request_timeout: None,
                    allow_tools: false,
                },
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, LlmError::TotalPrivacyBlocked(_)));

        // ProManager and FreeManagedCloudManager make zero outbound requests when total_privacy_mode is true.
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                    .await;
            }
        });
        let base = format!("http://{addr}");

        let raw_store = Arc::new(InMemorySettings::new());
        raw_store.put_bool("total_privacy_mode", true);
        let settings = AppSettings::new(raw_store);
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &base, &base);
        let pro = ProManager::new(settings.clone(), prov.clone());
        let free = FreeManagedCloudManager::new(settings, prov);

        assert!(
            pro.redeem("GESTU-AAAAA-BBBBB-CCCCC-DDDDD", 1_700_000_000_000)
                .await
                .is_err()
        );
        assert!(pro.ensure_free_token().await.is_err());
        assert!(
            free.ensure_free_token(true, 1_700_000_000_000)
                .await
                .is_err()
        );
        assert_eq!(free.state().phase, FreeManagedCloudPhase::BlockedPrivacy);
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // Quick SteeringQueue sanity check alongside.
        let q = SteeringQueue::new();
        q.enqueue("   ");
        assert!(!q.has_pending());
        q.enqueue("stop and summarize");
        assert!(q.has_pending());
        assert_eq!(q.drain(), vec!["stop and summarize".to_string()]);
        assert!(!q.has_pending());
        assert_eq!(steer_delivery_for(true), SteerDelivery::WaitForBoundary);
        assert_eq!(steer_delivery_for(false), SteerDelivery::InterruptStream);

        // Loopback candidate succeeds even with Total Privacy enabled.
        let ok_url = spawn_http_sequence(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"LocalOnly\"}}]}\n\ndata: [DONE]\n\n".to_string(),
        ])
        .await;
        let res = engine
            .run_turn_with_options(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "loopback".into(),
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            base_url: ok_url,
                            model_id: "local-m".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history: vec![],
                    system_prompt: None,
                    request_timeout: None,
                    allow_tools: false,
                },
                None,
                None,
                None,
                TurnOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(res.last().unwrap().text(), "LocalOnly");
    }

    #[tokio::test]
    async fn pro_unlock_keeps_free_limits_and_meta_keeps_its_own_routing() {
        use crate::pro::{FREE_MANAGED_MODEL_ALIAS, ProPlan};
        use gestu_storage::models::ServiceInstance;
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let base = spawn_http_sequence(["gestu_pro_monthly", "gestu_pro_lifetime"]
            .into_iter().map(|plan| {
                let body = serde_json::json!({
                    "ok":true,"licenceToken":"test-seat","plan":plan,
                    "virtualKey": if plan.ends_with("lifetime") {"lifetime_no_cloud"} else {"test-managed"}
                });
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{body}")
            }).collect()).await;
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &base, &base);
        let pro = ProManager::new(settings.clone(), prov);
        let code = "GESTU-AAAAA-BBBBB-CCCCC-DDDDD";
        pro.redeem(code, 1000).await.unwrap();
        assert_eq!(pro.entitlement().plan, ProPlan::Pro);
        assert!(pro.select_paid_cloud());
        let own = ServiceInstance {
            instance_id: "personal-meta".into(),
            service_id: "meta".into(),
        };
        settings.set_instance_api_key(&own.instance_id, "my-provider");
        assert!(pro.managed_base_url_for_instance(&own).is_none());
        assert!(pro.managed_prompt_alias(&own).is_none());
        pro.redeem(code, 2000).await.unwrap();
        assert!(pro.is_pro_features_unlocked(2000));
        assert_eq!(pro.entitlement().plan, ProPlan::Unlock);
        assert_eq!(
            pro.entitlement().plan.model_alias(),
            FREE_MANAGED_MODEL_ALIAS
        );
        assert!(pro.virtual_key().is_empty());
        assert!(!pro.select_paid_cloud());
    }

    #[tokio::test]
    async fn ultra_redeem_routes_to_gestu_ultra_with_uncapped_quota_and_clock_relock() {
        use crate::pro::{
            MANAGED_PROXY_BASE_URL, MILLIS_PER_DAY, ProPlan, ULTRA_MANAGED_MODEL_ALIAS,
        };
        use gestu_storage::models::ServiceInstance;

        let now = chrono::Utc::now().timestamp_millis();
        let period_end = now + 30 * MILLIS_PER_DAY;
        let monthly_resp = serde_json::json!({
            "ok": true,
            "licenceToken": "seat-ultra-m",
            "plan": "gestu_ultra_monthly",
            "status": "active",
            "virtualKey": "msk_ultra_m",
            "proxyBaseUrl": MANAGED_PROXY_BASE_URL,
            "periodEnd": period_end,
            "quotaUsed": 1200,
            "quotaLimit": 0,
            "deviceLimit": 2,
            "devicesUsed": 1
        });
        let yearly_canceled_resp = serde_json::json!({
            "ok": true,
            "licenceToken": "seat-ultra-y",
            "plan": "gestu_ultra_yearly",
            "status": "canceled",
            "virtualKey": "msk_ultra_y",
            "proxyBaseUrl": MANAGED_PROXY_BASE_URL,
            "periodEnd": period_end,
            "notAfter": period_end + 7 * MILLIS_PER_DAY,
            "quotaUsed": 0,
            "quotaLimit": 0,
            "deviceLimit": 2,
            "devicesUsed": 1
        });
        let base = spawn_http_sequence(vec![
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{monthly_resp}"),
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{yearly_canceled_resp}"
            ),
        ])
        .await;
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &base, &base);
        let pro = ProManager::new(settings.clone(), prov);
        let code = "GESTU-ULTRA-11111-22222-33333";

        // Monthly Ultra: active, gestu-ultra alias, limit_tokens stays 0 (not Pro 15M)
        pro.redeem(code, now).await.unwrap();
        assert_eq!(pro.entitlement_at(now).plan, ProPlan::Ultra);
        assert_eq!(pro.effective_plan(now), ProPlan::Ultra);
        assert_eq!(pro.quota().limit_tokens, 0);
        assert!(pro.select_paid_cloud());
        let paid_inst = ServiceInstance {
            instance_id: crate::pro::PAID_MANAGED_INSTANCE_ID.into(),
            service_id: crate::pro::MANAGED_SERVICE_ID.into(),
        };
        assert_eq!(
            pro.managed_prompt_alias(&paid_inst).as_deref(),
            Some(ULTRA_MANAGED_MODEL_ALIAS)
        );
        assert_eq!(pro.display_name_for_instance(&paid_inst), "Gestu Ultra");
        assert!(pro.is_pro_features_unlocked(now));

        // Yearly canceled Ultra: active before period_end, relocked strictly at period_end
        pro.redeem(code, now).await.unwrap();
        let meta = crate::catalog::service_by_id("meta");
        assert_eq!(pro.entitlement_at(period_end - 1).plan, ProPlan::Ultra);
        assert!(
            pro.managed_base_url_for_service_at(&meta, period_end - 1)
                .is_some()
        );
        assert_eq!(pro.effective_plan(period_end), ProPlan::Free);
        assert!(!pro.is_pro_features_unlocked(period_end));
        assert!(pro.virtual_key_at(period_end).is_empty());
        assert!(
            pro.managed_base_url_for_service_at(&meta, period_end)
                .is_none()
        );
        assert_eq!(pro.entitlement_at(period_end).status, "expired");
        assert_eq!(pro.effective_plan(now + 30 * MILLIS_PER_DAY), ProPlan::Free);
    }

    #[test]
    fn free_managed_desktop_requires_explicit_selection_even_on_legacy_profiles() {
        use crate::pro::{FREE_MANAGED_INSTANCE_ID, FreeManagedCloudManager};
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::new(reqwest::Client::new());
        let free = FreeManagedCloudManager::new(settings.clone(), prov);
        assert!(settings.configured_service_instances().is_empty());
        settings.set_current_service_id(FREE_MANAGED_INSTANCE_ID);
        assert!(free.check_access().is_err());
        settings.set_total_privacy_mode(true);
        assert!(!free.select_for_chat());
        assert!(settings.configured_service_instances().is_empty());
        settings.set_total_privacy_mode(false);
        assert!(free.select_for_chat());
        assert!(free.check_access().is_ok());
        assert!(free.virtual_key(1000).is_empty());
        assert_eq!(settings.current_service_id(), FREE_MANAGED_INSTANCE_ID);
        settings.set_current_service_id("personal");
        assert!(free.check_access().is_err());
        assert_eq!(settings.current_service_id(), "personal");
        assert!(free.select_for_chat());
        assert_eq!(settings.configured_service_instances().len(), 1);
    }

    #[tokio::test]
    async fn free_managed_cloud_has_no_local_reply_cap_and_repairs_on_401() {
        use crate::pro::{FREE_MANAGED_INSTANCE_ID, FreeManagedCloudManager};
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let repair_resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true,\"virtualKey\":\"free_vk_repaired\",\"proxyBaseUrl\":\"https://api.gestu.ca\"}";
        let prov_base = spawn_http_sequence(vec![repair_resp.to_string()]).await;
        let prov =
            ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &prov_base, &prov_base);
        let manager = Arc::new(FreeManagedCloudManager::new(settings.clone(), prov));
        assert!(manager.select_for_chat());
        let engine =
            ChatTurnEngine::new(reqwest::Client::new(), None).with_free_cloud(manager.clone());
        let ok = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\r\n\r\n",
            "data: [DONE]\r\n\r\n"
        );
        // 8 successful turns (> legacy 5-reply cap), then a 401 followed by a successful retry
        // after automatic note_unauthorized() re-mint, plus 1 personal-key turn.
        let mut responses = vec![ok.to_owned(); 8];
        responses.push("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_owned());
        responses.push(ok.to_owned());
        responses.push(ok.to_owned());
        let url = spawn_http_sequence(responses).await;
        let turn = |free_route: bool, api_key: &str| TurnParams {
            candidates: vec![ProviderCandidate {
                instance_id: if free_route {
                    FREE_MANAGED_INSTANCE_ID
                } else {
                    "personal"
                }
                .into(),
                service: service_by_id("openai-compatible"),
                credentials: ServiceCredentials {
                    api_key: api_key.into(),
                    base_url: url.clone(),
                    model_id: "fixture".into(),
                    is_free_managed_route: free_route,
                    ..Default::default()
                },
                fallback_display_name: None,
            }],
            history: vec![],
            system_prompt: None,
            request_timeout: None,
            allow_tools: false,
        };
        for _ in 0..8 {
            engine
                .run_turn(turn(true, "free_vk_initial"), None, None, None)
                .await
                .unwrap();
        }
        // Gateway returns 401 -> automatically calls note_unauthorized(), re-mints free_vk_repaired,
        // and retries the turn seamlessly.
        let repaired = engine
            .run_turn(turn(true, "free_vk_stale"), None, None, None)
            .await
            .unwrap();
        assert_eq!(repaired.last().unwrap().text(), "hello");
        assert_eq!(manager.virtual_key(9_999_999_999_999), "free_vk_repaired");
        assert!(manager.can_route(9_999_999_999_999));

        // Personal API keys continue to work normally.
        engine
            .run_turn(turn(false, "sk-personal"), None, None, None)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn free_managed_cloud_is_server_guided_without_local_quota_or_timeframe_lockout() {
        use crate::pro::{
            FREE_MANAGED_INSTANCE_ID, FREE_MANAGED_MODEL_ALIAS, FreeManagedCloudManager,
            FreeManagedCloudPhase, MILLIS_PER_DAY, billing_period_id_for,
            normalize_free_managed_base_url, roll_free_managed_quota_if_needed,
        };
        use crate::stream::LlmError;

        assert_eq!(
            normalize_free_managed_base_url("https://api.gestu.ca"),
            "https://api.gestu.ca/v1"
        );
        assert_eq!(
            normalize_free_managed_base_url("https://evil.example/v1"),
            "https://api.gestu.ca/v1"
        );
        // 2026-01-15 UTC -> "2026-01"
        let jan_ms = 1_768_435_200_000i64;
        let feb_ms = jan_ms + 31 * MILLIS_PER_DAY;
        let far_future_ms = jan_ms + 120 * MILLIS_PER_DAY;
        assert_eq!(billing_period_id_for(jan_ms), "2026-01");
        assert_eq!(billing_period_id_for(feb_ms), "2026-02");

        // Server returns a short expiresAt — client MUST NOT locally expire or discard it.
        let prov_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            serde_json::json!({
                "ok": true,
                "virtualKey": "free_vk_1",
                "proxyBaseUrl": "https://api.gestu.ca",
                "expiresAt": jan_ms + 1_000,
                "quotaPeriod": "2026-01",
                "quotaUsed": 100,
                "quotaLimit": 200000,
                "quotaRenewsAt": 1_769_904_000_000i64
            })
        );
        let prov_base = spawn_http_sequence(vec![prov_resp]).await;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov =
            ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &prov_base, &prov_base);
        let pro = ProManager::new(settings.clone(), prov.clone());
        let free = Arc::new(FreeManagedCloudManager::new(settings.clone(), prov));

        assert!(free.select_for_chat());
        let key = free.ensure_free_token(false, jan_ms).await.unwrap();
        assert_eq!(key, "free_vk_1");
        assert!(free.can_route(jan_ms));
        assert_eq!(free.state().phase, FreeManagedCloudPhase::Ready);
        assert_eq!(free.model_alias(), FREE_MANAGED_MODEL_ALIAS);
        assert!(free.is_free_managed_route(FREE_MANAGED_INSTANCE_ID, "openai-compatible", ""));
        assert!(settings.service_instance_enabled(FREE_MANAGED_INSTANCE_ID));

        // Roll forward to next month zeros usage telemetry.
        let rolled = roll_free_managed_quota_if_needed(&free.state().quota, feb_ms);
        assert_eq!(rolled.period_id, "2026-02");
        assert_eq!(rolled.used_tokens, 0);

        // 1. No in-app timeframe lockout: 120 days past expiresAt, credential stays usable and
        //    neither ProManager::free_virtual_key nor FreeManagedCloudManager discards it.
        assert_eq!(free.virtual_key(far_future_ms), "free_vk_1");
        assert_eq!(pro.free_virtual_key(), "free_vk_1");
        assert!(free.can_route(far_future_ms));
        assert_eq!(
            free.ensure_free_token(false, far_future_ms).await.unwrap(),
            "free_vk_1"
        );

        // 2. No in-app usage/quota lockout: reaching local token limit keeps route enabled.
        let mut exhausted = free.state().quota;
        exhausted.used_tokens = exhausted.limit_tokens;
        free.adopt_quota(Some(&exhausted), 0, jan_ms);
        assert!(free.state().quota.is_exhausted());
        assert!(free.can_route(far_future_ms));
        assert!(settings.service_instance_enabled(FREE_MANAGED_INSTANCE_ID));

        // 3. Live 402/429 from Cloudflare surfaces structured QuotaExceeded for that turn and
        //    records telemetry, WITHOUT disabling the Free row or blocking the next turn.
        let lockout_resp = concat!(
            "HTTP/1.1 402 Payment Required\r\n",
            "Content-Type: application/json\r\n",
            "X-Gestu-Quota-Period: 2026-01\r\n",
            "X-Gestu-Quota-Used: 200000\r\n",
            "X-Gestu-Quota-Limit: 200000\r\n",
            "X-Gestu-Quota-Renews-At: 1769904000000\r\n\r\n",
            "{\"error\":{\"message\":\"Monthly Free allowance spent\"}}"
        );
        let ok_next_turn = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"still routable\"}}]}\r\n\r\n",
            "data: [DONE]\r\n\r\n"
        );
        let chat_url =
            spawn_http_sequence(vec![lockout_resp.to_string(), ok_next_turn.to_string()]).await;
        let engine =
            ChatTurnEngine::new(reqwest::Client::new(), None).with_free_cloud(free.clone());
        let make_turn = || TurnParams {
            candidates: vec![ProviderCandidate {
                instance_id: FREE_MANAGED_INSTANCE_ID.into(),
                service: service_by_id("openai-compatible"),
                credentials: ServiceCredentials {
                    api_key: key.clone(),
                    base_url: chat_url.clone(),
                    model_id: FREE_MANAGED_MODEL_ALIAS.into(),
                    is_free_managed_route: true,
                    ..Default::default()
                },
                fallback_display_name: None,
            }],
            history: vec![],
            system_prompt: None,
            request_timeout: None,
            allow_tools: false,
        };
        let err = engine
            .run_turn(make_turn(), None, None, None)
            .await
            .unwrap_err();

        match err {
            LlmError::QuotaExceeded {
                is_free_tier,
                resets_at,
                message,
                ..
            } => {
                assert!(is_free_tier);
                assert_eq!(resets_at, Some(1_769_904_000_000));
                assert!(message.contains("Monthly Free allowance spent"));
            }
            other => panic!("expected QuotaExceeded, got {other:?}"),
        }
        assert_eq!(free.state().phase, FreeManagedCloudPhase::QuotaExhausted);
        assert!(free.can_route(far_future_ms));
        assert!(settings.service_instance_enabled(FREE_MANAGED_INSTANCE_ID));

        // Next turn still routes to Cloudflare and succeeds when server permits it.
        let next_msgs = engine
            .run_turn(make_turn(), None, None, None)
            .await
            .unwrap();
        assert_eq!(next_msgs.last().unwrap().text(), "still routable");

        // 4. Paid precedence & expiry reconciliation: active Pro disables Free row, and once Pro
        //    expires (is_pro_active -> false), Free reconciles back to enabled & routable.
        free.reconcile_route(true, far_future_ms);
        assert!(!settings.service_instance_enabled(FREE_MANAGED_INSTANCE_ID));
        free.reconcile_route(false, far_future_ms);
        assert!(settings.service_instance_enabled(FREE_MANAGED_INSTANCE_ID));
        assert_eq!(free.state().phase, FreeManagedCloudPhase::Ready);
        assert!(free.can_route(far_future_ms));

        // 5. Total Privacy Mode still fails closed.
        free.set_total_privacy(true);
        assert!(!free.can_route(far_future_ms));
        assert!(free.virtual_key(far_future_ms).is_empty());
        assert!(pro.free_virtual_key().is_empty());
    }

    struct MixedReadWriteExecutor {
        read_count: AtomicUsize,
        write_count: AtomicUsize,
        steer_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    }

    impl ToolExecutor for MixedReadWriteExecutor {
        fn tool_schemas(&self) -> Vec<ToolSchema> {
            vec![
                ToolSchema {
                    name: "fs_read".into(),
                    description: "read".into(),
                    parameters: serde_json::json!({ "type": "object" }),
                },
                ToolSchema {
                    name: "fs_write".into(),
                    description: "write".into(),
                    parameters: serde_json::json!({ "type": "object" }),
                },
            ]
        }

        fn is_write_tool(&self, name: &str) -> bool {
            name == "fs_write"
        }

        fn execute_tool<'a>(
            &'a self,
            call: &'a ToolCallRecord,
        ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
            Box::pin(async move {
                if call.name == "fs_write" {
                    self.write_count.fetch_add(1, Ordering::SeqCst);
                } else {
                    self.read_count.fetch_add(1, Ordering::SeqCst);
                    if let Some(tx) = &self.steer_tx {
                        let _ = tx.send("Actually keep the reply in French.".to_string());
                    }
                }
                ToolExecutionOutput {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: "{\"ok\":true}".to_string(),
                    succeeded: true,
                    duration_ms: 2,
                }
            })
        }
    }

    #[tokio::test]
    async fn engine_dry_run_steering_compaction_and_telemetry() {
        use crate::engine::TurnOptions;

        let captured_requests = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let cap_clone = captured_requests.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let round1 = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
            "{\"index\":0,\"id\":\"c_read\",\"function\":{\"name\":\"fs_read\",\"arguments\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}},",
            "{\"index\":1,\"id\":\"c_write\",\"function\":{\"name\":\"fs_write\",\"arguments\":\"{\\\"path\\\":\\\"b.txt\\\"}\"}}",
            "]}}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":50,\"prompt_cache_hit_tokens\":200}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();
        let round2 = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Bonjour!\"}}],\"usage\":{\"prompt_tokens\":1200,\"completion_tokens\":30,\"prompt_cache_hit_tokens\":400}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_string();

        tokio::spawn(async move {
            for resp in [round1, round2] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                cap_clone
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let (steer_tx, mut steer_rx) = tokio::sync::mpsc::unbounded_channel();
        let exec = MixedReadWriteExecutor {
            read_count: AtomicUsize::new(0),
            write_count: AtomicUsize::new(0),
            steer_tx: Some(steer_tx),
        };

        // Seed long history to also trigger pre-request compaction under a 2048-token override.
        let mut history = Vec::new();
        for i in 0..6 {
            history.push(ChatMessage {
                id: format!("u{i}"),
                role: ChatRole::User,
                parts: vec![MessagePart::Text(format!(
                    "Old turn {i}: {}",
                    "context text ".repeat(50)
                ))],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 1_700_000_000_000,
                stat: None,
                created_files: vec![],
            });
            history.push(ChatMessage {
                id: format!("a{i}"),
                role: ChatRole::Assistant,
                parts: vec![MessagePart::Text(format!(
                    "Old answer {i}: {}",
                    "reply text ".repeat(50)
                ))],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 1_700_000_000_001,
                stat: None,
                created_files: vec![],
            });
        }

        let trace_tmp =
            std::env::temp_dir().join(format!("gestu-engine-trace-{}", uuid::Uuid::new_v4()));
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None)
            .with_dry_run(true)
            .with_trace_dir(&trace_tmp);
        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();

        let final_history = engine
            .run_turn_with_options(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "or-ds".into(),
                        service: service_by_id("openrouter"),
                        credentials: ServiceCredentials {
                            api_key: "sk-test".into(),
                            base_url: format!("http://{addr}"),
                            model_id: "deepseek-flash".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history,
                    system_prompt: Some("You are helpful.".into()),
                    request_timeout: None,
                    allow_tools: true,
                },
                Some(&exec),
                Some(&ev_tx),
                None,
                TurnOptions {
                    steering_rx: Some(&mut steer_rx),
                    context_window_override: Some(2_048),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        // Dry-run: read tool executed once, write tool NEVER executed!
        assert_eq!(exec.read_count.load(Ordering::SeqCst), 1);
        assert_eq!(exec.write_count.load(Ordering::SeqCst), 0);
        assert!(final_history.iter().any(|m| {
            m.role == ChatRole::Tool
                && m.tool_result().is_some_and(|(_, name, content, _)| {
                    name.as_deref() == Some("fs_write") && content.contains("\"dry_run\":true")
                })
        }));

        // Steering note was appended to history and sent on round 2.
        assert!(
            final_history
                .iter()
                .any(|m| m.role == ChatRole::User && m.text().contains("keep the reply in French"))
        );
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].contains("Earlier conversation compacted"));
        assert!(reqs[1].contains("keep the reply in French"));

        // Verify Compaction status, Steering status, and Telemetry event with cost estimate.
        let mut saw_compacting = false;
        let mut saw_steering = false;
        let mut telemetry = None;
        let mut completed_stats = None;
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                TurnEvent::Status(s) if s == "Compacting context..." => saw_compacting = true,
                TurnEvent::Status(s) if s.contains("steering") => saw_steering = true,
                TurnEvent::Telemetry {
                    input_tokens,
                    output_tokens,
                    cache_hit_tokens,
                    estimated_cost_usd,
                    ..
                } => {
                    telemetry = Some((
                        input_tokens,
                        output_tokens,
                        cache_hit_tokens,
                        estimated_cost_usd,
                    ));
                }
                TurnEvent::Completed { stats, .. } => {
                    completed_stats = Some(stats);
                }
                _ => {}
            }
        }
        assert!(saw_compacting);
        assert!(saw_steering);
        let (in_tok, out_tok, cache_tok, cost) = telemetry.expect("telemetry emitted");
        assert_eq!(in_tok, 2_200);
        assert_eq!(out_tok, 80);
        assert_eq!(cache_tok, 600);
        assert!(cost.expect("deepseek cost estimated") > 0.0);
        let stats = completed_stats.expect("completed event with stats");
        assert_eq!(stats.cache_hit_tokens, 600);
        assert_eq!(stats.cache_miss_tokens, 1_600);

        // Verify structured JSONL trace captured every step & tool call verbatim without leaking secrets.
        let trace_path = crate::trace_log::daily_trace_path(&trace_tmp);
        let trace_raw = std::fs::read_to_string(&trace_path).expect("trace jsonl written");
        assert!(
            !trace_raw.contains("sk-test"),
            "trace must never leak API keys"
        );
        let events: Vec<serde_json::Value> = trace_raw
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid jsonl line"))
            .collect();
        let names: Vec<&str> = events.iter().filter_map(|e| e["event"].as_str()).collect();
        assert!(
            names.contains(&"turn_start"),
            "missing turn_start: {names:?}"
        );
        assert!(
            names.contains(&"compaction"),
            "missing compaction: {names:?}"
        );
        assert!(
            names.contains(&"llm_response"),
            "missing llm_response: {names:?}"
        );
        assert!(
            names.contains(&"tool_start"),
            "missing tool_start: {names:?}"
        );
        assert!(names.contains(&"tool_end"), "missing tool_end: {names:?}");
        assert!(names.contains(&"steering"), "missing steering: {names:?}");
        assert!(
            names.contains(&"turn_complete"),
            "missing turn_complete: {names:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| e["event"] == "tool_end" && e["name"] == "fs_read" && e["mode"] == "exec"),
            "missing exec fs_read tool_end in {events:?}"
        );
        assert!(
            events.iter().any(|e| e["event"] == "tool_end"
                && e["name"] == "fs_write"
                && e["mode"] == "dry_run"),
            "missing dry_run fs_write tool_end in {events:?}"
        );
        let _ = std::fs::remove_dir_all(&trace_tmp);
    }

    #[test]
    fn prompt_local_vs_remote_has_compact_choice_card_anti_lookup_and_android_parity() {
        use crate::prompt::{
            DEFAULT_STRUCTURED_LEARNING_SECTION, DEFAULT_TOOL_USE_SECTION,
            REMOTE_MEMORY_BUDGET_CHARS,
        };
        use crate::prompt_ui::{UI_NO_TOOL_LOOKUP_RULE, compact_local_ui_section};
        use gestu_storage::models::{MemoryCategory, MemoryEntry};

        assert_eq!(REMOTE_MEMORY_BUDGET_CHARS, 3_200);
        assert!(DEFAULT_TOOL_USE_SECTION.contains("NEVER call file, web, memory, or tool-search"));
        assert!(DEFAULT_STRUCTURED_LEARNING_SECTION.contains("memory_store"));
        assert!(DEFAULT_STRUCTURED_LEARNING_SECTION.contains("skill_create"));
        assert!(DEFAULT_STRUCTURED_LEARNING_SECTION.contains("memory_log"));
        assert!(DEFAULT_STRUCTURED_LEARNING_SECTION.contains("memory_search"));

        let compact_with_art = compact_local_ui_section(true);
        assert!(
            compact_with_art.len() >= 850 && compact_with_art.len() <= 2_100,
            "expected compact local UI ~1.0-2.1 KB, got {} bytes",
            compact_with_art.len()
        );
        assert!(compact_with_art.contains(UI_NO_TOOL_LOOKUP_RULE));
        assert!(compact_with_art.contains("```gestu-ui"));
        assert!(compact_with_art.contains("\"type\":\"choice\""));
        assert!(compact_with_art.contains("\"detail\""));
        assert!(compact_with_art.contains("gestu-widget"));
        assert!(compact_with_art.contains("- `gestu-art` (SVG)"));
        assert!(!compact_local_ui_section(false).contains("- `gestu-art` (SVG)"));

        let mem = MemoryEntry {
            key: "fav_trail".into(),
            content: "Prefers moderate loop hikes".into(),
            created_at: 1_735_689_600_000, // 2025-01-01T00:00:00Z
            updated_at: 1_735_689_600_000,
            category: MemoryCategory::Preference,
            hit_count: 1,
            source: None,
        };

        let local_prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatLocal),
            soul: "You are Gestu.",
            has_tools: true,
            dynamic_ui: true,
            vector_art: true,
            preference_memories: std::slice::from_ref(&mem),
            ..Default::default()
        });
        assert!(local_prompt.contains("## Interactive UI & Widgets"));
        assert!(!local_prompt.contains("## Dynamic UI\n"));
        assert!(local_prompt.contains("[2025-01-01] **fav_trail**"));

        let remote_prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu.",
            has_tools: true,
            memory_enabled: true,
            dynamic_ui: true,
            vector_art: true,
            email_accounts: vec!["alice@example.com".into()],
            last_ui_issues: Some("Unknown node type 'tabs_v2'".to_string()),
            last_widget_report: Some("Blocked external script URL".to_string()),
            preference_memories: std::slice::from_ref(&mem),
            ..Default::default()
        });
        assert!(remote_prompt.contains("## Dynamic UI"));
        assert!(remote_prompt.contains(UI_NO_TOOL_LOOKUP_RULE));
        assert!(remote_prompt.contains("## Email Accounts"));
        assert!(remote_prompt.contains("alice@example.com"));
        assert!(remote_prompt.contains("Sending policy"));
        assert!(remote_prompt.contains("## UI Issues In Your Last Layout"));
        assert!(remote_prompt.contains("Unknown node type 'tabs_v2'"));
        assert!(remote_prompt.contains("## Live Widget Report For Your Last Answer"));
        assert!(remote_prompt.contains("Blocked external script URL"));
        assert!(remote_prompt.contains("[2025-01-01] **fav_trail**"));
    }

    #[test]
    fn tool_call_id_normalization_is_consistent_across_providers() {
        use crate::messages::{MAX_TOOL_CALL_ID_LEN, normalize_tool_call_id};

        let messy_id = format!("call:gemini/tool.v1#{}", "x".repeat(80));
        let norm = normalize_tool_call_id(&messy_id, 1);
        assert!(norm.len() <= MAX_TOOL_CALL_ID_LEN);
        assert!(
            norm.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
        // Two long IDs sharing a 70-char prefix must remain distinct after normalization.
        let messy_id_2 = format!("call:gemini/tool.v1#{}y", "x".repeat(80));
        assert_ne!(norm, normalize_tool_call_id(&messy_id_2, 2));

        let msgs = vec![
            OpenAIMessage {
                role: "user".into(),
                content: Some(serde_json::json!("Check files")),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
            OpenAIMessage {
                role: "assistant".into(),
                content: None,
                tool_calls: Some(vec![crate::messages::OpenAIToolCall {
                    id: messy_id.clone(),
                    kind: "function".into(),
                    function: crate::messages::OpenAIFunctionCall {
                        name: "fs_list".into(),
                        arguments: "{}".into(),
                    },
                    responses_reasoning_items: None,
                }]),
                tool_call_id: None,
                reasoning_content: None,
            },
            OpenAIMessage {
                role: "tool".into(),
                content: Some(serde_json::json!("[]")),
                tool_calls: None,
                tool_call_id: Some(messy_id.clone()),
                reasoning_content: None,
            },
        ];

        let sanitized = sanitize_tool_messages(&msgs, false);
        let assistant_id = &sanitized[1].tool_calls.as_ref().unwrap()[0].id;
        let tool_id = sanitized[2].tool_call_id.as_deref().unwrap();
        assert_eq!(assistant_id, tool_id);
        assert!(assistant_id.len() <= MAX_TOOL_CALL_ID_LEN);
        assert!(
            assistant_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );

        // Anthropic builder also normalizes matching tool_use / tool_result IDs.
        let chat_msgs = vec![
            ChatMessage {
                id: "u1".into(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text("go".into())],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 1,
                stat: None,
                created_files: vec![],
            },
            ChatMessage {
                id: "a1".into(),
                role: ChatRole::Assistant,
                parts: vec![MessagePart::ToolCall {
                    id: messy_id.clone(),
                    name: "fs_list".into(),
                    arguments: "{}".into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                }],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 2,
                stat: None,
                created_files: vec![],
            },
            ChatMessage {
                id: "t1".into(),
                role: ChatRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_call_id: Some(messy_id),
                    tool_name: Some("fs_list".into()),
                    content: "ok".into(),
                    duration_ms: Some(1),
                }],
                attachments: vec![],
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: 3,
                stat: None,
                created_files: vec![],
            },
        ];
        let ant = build_anthropic_messages(&chat_msgs);
        let use_id = ant[1].content[0]["id"].as_str().unwrap();
        let res_id = ant[2].content[0]["tool_use_id"].as_str().unwrap();
        assert_eq!(use_id, res_id);
        assert!(use_id.len() <= MAX_TOOL_CALL_ID_LEN);
        assert!(
            use_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
    }

    #[tokio::test]
    async fn empty_search_loop_guard_injects_stop_and_terminates_cleanly() {
        use crate::engine::{is_empty_search_result, is_search_or_list_tool};

        assert!(is_search_or_list_tool("fs_search"));
        assert!(is_search_or_list_tool("memory_search"));
        assert!(is_search_or_list_tool("find_tools"));
        assert!(!is_search_or_list_tool("fs_write"));

        assert!(is_empty_search_result(
            "fs_search",
            r#"{"count":0,"matches":[]}"#
        ));
        assert!(is_empty_search_result("memory_search", r#"{"results":[]}"#));
        assert!(is_empty_search_result("fs_list", r#"{"entries":[]}"#));
        assert!(!is_empty_search_result(
            "fs_search",
            r#"{"count":1,"matches":["a.txt"]}"#
        ));

        struct EmptySearchExecutor {
            calls: AtomicUsize,
        }
        impl ToolExecutor for EmptySearchExecutor {
            fn tool_schemas(&self) -> Vec<ToolSchema> {
                vec![ToolSchema {
                    name: "fs_search".into(),
                    description: "Search files".into(),
                    parameters: serde_json::json!({"type":"object"}),
                }]
            }
            fn is_write_tool(&self, _name: &str) -> bool {
                false
            }
            fn execute_tool<'a>(
                &'a self,
                call: &'a ToolCallRecord,
            ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let id = call.id.clone();
                let name = call.name.clone();
                Box::pin(async move {
                    ToolExecutionOutput {
                        tool_call_id: id,
                        tool_name: name,
                        content: r#"{"count":0,"matches":[]}"#.into(),
                        succeeded: true,
                        duration_ms: 1,
                    }
                })
            }
        }

        // Stubborn model varies query arguments on every iteration trying to find docs.
        let responses: Vec<String> = (1..=8)
            .map(|i| {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"s{i}\",\"function\":{{\"name\":\"fs_search\",\"arguments\":\"{{\\\"query\\\":\\\"gestu-ui-{i}\\\"}}\"}}}}]}}}}]}}\n\n\
data: [DONE]\n\n"
                )
            })
            .collect();

        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_srv = captured.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for body in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 32768];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                captured_srv
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let exec = EmptySearchExecutor {
            calls: AtomicUsize::new(0),
        };
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None);
        let history = vec![ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Show me a choice card".into())],
            attachments: vec![],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1,
            stat: None,
            created_files: vec![],
        }];

        let out = engine
            .run_turn(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "local".into(),
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            base_url: format!("http://{addr}"),
                            model_id: "local-test".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history,
                    system_prompt: Some("You are Gestu.".into()),
                    request_timeout: None,
                    allow_tools: true,
                },
                Some(&exec),
                None,
                None,
            )
            .await
            .unwrap();

        // Exactly 4 empty searches executed; iteration 5 saw STOP SEARCHING and aborted cleanly
        // without executing a 5th search!
        assert_eq!(exec.calls.load(Ordering::SeqCst), 4);
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 5);
        assert!(reqs[4].contains("STOP SEARCHING"));
        assert!(
            out.last()
                .unwrap()
                .text()
                .contains("4 non-progressing search")
        );
    }

    #[test]
    fn weighted_tok_per_sec_timeouts_and_local_thinking_budget() {
        use crate::adapters::{
            DEFAULT_LOCAL_FIRST_BYTE_TIMEOUT, DEFAULT_REMOTE_FIRST_BYTE_TIMEOUT,
            effective_first_byte_timeout,
        };
        use crate::engine::compute_weighted_tok_per_sec;
        use crate::local_llama::apply_local_thinking;
        use crate::stream::ThinkingDepth;
        use std::time::Duration;

        // Weighted local tok/s: 200 tokens over 5000ms (40 tok/s) + 10 tokens over 2000ms (5 tok/s)
        // = 210 / 7.0s = 30.0 tok/s (not overwritten by final 5 tok/s iteration!).
        let weighted = compute_weighted_tok_per_sec(210.0, 7_000.0, Some(5.0), 210, 7_000.0);
        assert!((weighted - 30.0).abs() < 1e-6);

        // Remote decode-only tok/s: 120 tokens in 3000ms decode = 40.0 tok/s.
        let decode_only = compute_weighted_tok_per_sec(0.0, 0.0, None, 120, 3_000.0);
        assert!((decode_only - 40.0).abs() < 1e-6);

        // TTFB timeout floor: local models always get >= 300s even if 180s requested.
        assert_eq!(
            effective_first_byte_timeout(true, Some(Duration::from_secs(180))),
            DEFAULT_LOCAL_FIRST_BYTE_TIMEOUT
        );
        assert_eq!(
            effective_first_byte_timeout(true, Some(Duration::from_secs(420))),
            Duration::from_secs(420)
        );
        assert_eq!(
            effective_first_byte_timeout(false, None),
            DEFAULT_REMOTE_FIRST_BYTE_TIMEOUT
        );

        // Local llama-server thinking budget sends BOTH reasoning_budget and thinking_budget_tokens.
        let mut off = serde_json::json!({});
        apply_local_thinking(&mut off, ThinkingDepth::Off);
        assert_eq!(off["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(off["reasoning_budget"], 0);
        assert_eq!(off["thinking_budget_tokens"], 0);

        let mut med = serde_json::json!({});
        apply_local_thinking(&mut med, ThinkingDepth::Medium);
        assert_eq!(med["chat_template_kwargs"]["enable_thinking"], true);
        assert_eq!(med["reasoning_budget"], 2048);
        assert_eq!(med["thinking_budget_tokens"], 2048);

        let mut max = serde_json::json!({});
        apply_local_thinking(&mut max, ThinkingDepth::Max);
        assert_eq!(max["chat_template_kwargs"]["enable_thinking"], true);
        assert_eq!(max["reasoning_budget"], -1);
    }

    #[tokio::test]
    async fn sse_chunk_idle_timeout_detects_stalled_stream() {
        use crate::sse::read_response_sse_with_idle_timeout;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"ok\":1}\n\n")
                .await;
            // Intentionally stall without closing the socket.
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let resp = reqwest::Client::new()
            .get(format!("http://{addr}"))
            .send()
            .await
            .unwrap();
        let err = read_response_sse_with_idle_timeout(resp, Duration::from_millis(80), |_| Ok(()))
            .await
            .err()
            .expect("stalled stream must error");
        assert!(err.to_string().contains("Stream stalled"), "got: {err}");
    }
}
