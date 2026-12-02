pub mod adapters;
pub mod catalog;
pub mod compaction;
pub mod engine;
pub mod local_llama;
pub mod messages;
pub mod pricing;
pub mod pro;
pub mod prompt;
pub mod prompt_ui;
pub mod sse;
pub mod stream;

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
    use crate::engine::{ChatTurnEngine, ProviderCandidate, ToolExecutionOutput, ToolExecutor, TurnEvent, TurnParams};
    use crate::messages::{OpenAIMessage, build_anthropic_messages, build_gemini_contents, sanitize_tool_messages};
    use crate::pro::{ProKeyProvisioner, ProManager};
    use crate::prompt::{ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant, build_chat_system_prompt};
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
    fn catalog_contains_all_31_providers_and_resolves_urls() {
        let services = all_services();
        assert_eq!(services.len(), 31);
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
        assert_eq!(ant[0].content, serde_json::json!("(The conversation so far.)"));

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
        assert!(res2.unwrap_err().to_string().contains("mid-stream disconnect"));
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
        let url = spawn_http_sequence(vec![tool_chunk.clone(), tool_chunk.clone(), tool_chunk]).await;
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
        let base = spawn_http_sequence(vec![claim_resp.to_string(), revoked_resp.to_string()]).await;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &base, &base);
        let pro = ProManager::new(settings, prov);

        let now = 1_700_000_000_000i64;
        let msg = pro.redeem("GESTU-AAAAA-BBBBB-CCCCC-DDDDD", now).await.unwrap();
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
        assert!(!is_candidate_allowed_in_total_privacy(&local_remote_url_cand));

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

        assert!(pro.redeem("GESTU-AAAAA-BBBBB-CCCCC-DDDDD", 1_700_000_000_000).await.is_err());
        assert!(pro.ensure_free_token().await.is_err());
        assert!(free.ensure_free_token(true, 1_700_000_000_000).await.is_err());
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
    async fn free_managed_cloud_provisions_tracks_quota_and_handles_402_lockout() {
        use crate::pro::{
            FREE_MANAGED_INSTANCE_ID, FREE_MANAGED_MODEL_ALIAS, FreeManagedCloudManager,
            FreeManagedCloudPhase, billing_period_id_for, normalize_free_managed_base_url,
            roll_free_managed_quota_if_needed,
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
        let feb_ms = jan_ms + 31 * 86_400_000i64;
        assert_eq!(billing_period_id_for(jan_ms), "2026-01");
        assert_eq!(billing_period_id_for(feb_ms), "2026-02");

        let prov_resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true,\"virtualKey\":\"free_vk_1\",\"proxyBaseUrl\":\"https://api.gestu.ca\",\"quotaPeriod\":\"2026-01\",\"quotaUsed\":100,\"quotaLimit\":200000,\"quotaRenewsAt\":1769904000000}";
        let prov_base = spawn_http_sequence(vec![prov_resp.to_string()]).await;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::with_endpoints(reqwest::Client::new(), &prov_base, &prov_base);
        let free = Arc::new(FreeManagedCloudManager::new(settings.clone(), prov));

        let key = free.ensure_free_token(false, jan_ms).await.unwrap();
        assert_eq!(key, "free_vk_1");
        assert!(free.can_route(jan_ms));
        assert_eq!(free.state().phase, FreeManagedCloudPhase::Ready);
        assert_eq!(free.model_alias(), FREE_MANAGED_MODEL_ALIAS);
        assert!(free.is_free_managed_route(FREE_MANAGED_INSTANCE_ID, "openai-compatible", ""));
        assert!(settings.service_instance_enabled(FREE_MANAGED_INSTANCE_ID));

        // Roll forward to next month zeros usage.
        let rolled = roll_free_managed_quota_if_needed(&free.state().quota, feb_ms);
        assert_eq!(rolled.period_id, "2026-02");
        assert_eq!(rolled.used_tokens, 0);

        // Simulated 402 QuotaExceeded from managed gateway triggers structured LlmError::QuotaExceeded
        // and updates FreeManagedCloudManager to QuotaExhausted (disabling the row).
        let lockout_resp = concat!(
            "HTTP/1.1 402 Payment Required\r\n",
            "Content-Type: application/json\r\n",
            "X-Gestu-Quota-Period: 2026-01\r\n",
            "X-Gestu-Quota-Used: 200000\r\n",
            "X-Gestu-Quota-Limit: 200000\r\n",
            "X-Gestu-Quota-Renews-At: 1769904000000\r\n\r\n",
            "{\"error\":{\"message\":\"Monthly Free allowance spent\"}}"
        );
        let chat_url = spawn_http_sequence(vec![lockout_resp.to_string()]).await;
        let engine = ChatTurnEngine::new(reqwest::Client::new(), None).with_free_cloud(free.clone());
        let err = engine
            .run_turn(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: FREE_MANAGED_INSTANCE_ID.into(),
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            api_key: key,
                            base_url: chat_url,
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
                },
                None,
                None,
                None,
            )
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
        assert!(!settings.service_instance_enabled(FREE_MANAGED_INSTANCE_ID));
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

        let engine = ChatTurnEngine::new(reqwest::Client::new(), None).with_dry_run(true);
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
                && m.tool_result()
                    .is_some_and(|(_, name, content, _)| {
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
    }
}
