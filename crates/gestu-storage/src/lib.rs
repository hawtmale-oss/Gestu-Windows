pub mod commitments;
pub mod cron;
pub mod daily_focus;
pub mod db;
pub mod email;
pub mod import_export;
pub mod ledgers;
pub mod memory;
pub mod models;
pub mod pm;
pub mod saved_apps;
pub mod settings;
pub mod tasks;

pub use commitments::CommitmentStore;
pub use cron::{CronError, CronExpression};
pub use daily_focus::{
    DailyFocusError, DailyFocusItem, DailyFocusStore, MAX_DAILY_FOCUS_TEXT_LEN,
    MAX_UNFINISHED_DAILY_FOCUS,
};
pub use db::{ConversationStore, DbError};
pub use email::{
    EmailAccountConfig, EmailAccountStore, EmailAccountSummary, EmailProviderPreset,
    detect_email_provider,
};
pub use import_export::{ImportSection, export_to_json, import_from_json};
pub use ledgers::{HeartbeatStore, RunLedgerStore, TrustLedgerStore};
pub use memory::{
    DailyMemoryEntry, DailyMemoryLogStore, MAX_DAILY_LOG_ENTRIES, MAX_DAILY_LOG_ENTRY_CHARS,
    MAX_MEMORY_ENTRIES, MemoryConsentClassifier, MemoryConsentQueueStore, MemoryStore,
    MemoryWriteDecision, MemoryWriteRequest, MemoryWriteTool, QueuedMemoryProposal, UserTextOrigin,
    UserTurnContext, fold_for_match,
};
pub use models::*;
pub use saved_apps::{MAX_SAVED_INTERACTIVE_APPS, SavedAppsStore, SavedInteractiveApp};
pub use settings::{AppSettings, SurveyPromptState};
pub use tasks::{AddTaskResult, STALE_RUN_CLAIM_MS, TaskStore};

pub fn sqlcipher_smoke() -> rusqlite::Result<String> {
    let conn = rusqlite::Connection::open_in_memory()?;
    conn.pragma_update(None, "key", "test-smoke-key")?;
    let ver: String = conn.pragma_query_value(None, "cipher_version", |row| row.get(0))?;
    Ok(ver)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use rusqlite::{Connection, params};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sqlcipher_reports_version_4() {
        let ver = sqlcipher_smoke().expect("sqlcipher smoke should succeed");
        assert!(ver.starts_with("4."), "unexpected cipher_version: {ver}");
    }

    #[test]
    fn plaintext_sqlite_auto_migrates_to_sqlcipher_and_preserves_backup() {
        let dir = temp_dir("gestu-sqlcipher-mig");
        let db_path = dir.join("conversations.db");

        // Build a plaintext Kotlin-compatible SQLite database (`user_version = 2`)
        {
            let plain = Connection::open(&db_path).unwrap();
            plain
                .execute_batch(
                    "CREATE TABLE conversationEntity (
                        id TEXT NOT NULL PRIMARY KEY,
                        title TEXT NOT NULL,
                        type TEXT NOT NULL,
                        createdAt INTEGER NOT NULL,
                        updatedAt INTEGER NOT NULL,
                        shellTranscriptJson TEXT NOT NULL
                    );
                    CREATE TABLE messageEntity (
                        conversationId TEXT NOT NULL,
                        orderIndex INTEGER NOT NULL,
                        messageJson TEXT NOT NULL,
                        PRIMARY KEY (conversationId, orderIndex)
                    );
                    PRAGMA user_version = 2;",
                )
                .unwrap();
            plain
                .execute(
                    "INSERT INTO conversationEntity (id, title, type, createdAt, updatedAt, shellTranscriptJson)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params!["c1", "Secret Project", "chat", 1000i64, 2000i64, "[]"],
                )
                .unwrap();
            let msg = PersistedMessage {
                id: "m1".into(),
                role: "user".into(),
                content: "SUPER_SECRET_PLAINTEXT_CANARY".into(),
                attachments: vec![],
                ui_submission: None,
                is_thinking: false,
                reasoning_content: None,
                tool_calls: vec![],
                tool_call_id: None,
                tool_name: None,
                tool_duration_ms: None,
                timestamp_epoch_ms: 1500,
                responses_id: None,
                stat: None,
                created_files: vec![],
                generated_images: vec![],
                story_notes: None,
                mime_type: None,
                data: None,
                file_name: None,
            };
            plain
                .execute(
                    "INSERT INTO messageEntity (conversationId, orderIndex, messageJson)
                     VALUES (?1, ?2, ?3)",
                    params!["c1", 0i64, serde_json::to_string(&msg).unwrap()],
                )
                .unwrap();
        }

        let hex_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        {
            let store = ConversationStore::open(&db_path, hex_key).expect("migrate & open");
            let convs = store.list_conversations().unwrap();
            assert_eq!(convs.len(), 1);
            assert_eq!(convs[0].title, "Secret Project");
            assert_eq!(convs[0].messages.len(), 1);
            assert_eq!(
                convs[0].messages[0].content,
                "SUPER_SECRET_PLAINTEXT_CANARY"
            );
        }

        // Verify raw file on disk is NOT plaintext SQLite and contains zero canary text
        let raw_bytes = std::fs::read(&db_path).unwrap();
        assert_ne!(&raw_bytes[..16], b"SQLite format 3\0");
        assert!(
            !raw_bytes
                .windows(b"SUPER_SECRET_PLAINTEXT_CANARY".len())
                .any(|w| w == b"SUPER_SECRET_PLAINTEXT_CANARY")
        );

        // Verify plaintext backup exists
        let has_backup = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("conversations.db.plaintext-backup-")
            });
        assert!(has_backup, "plaintext backup must be preserved");

        // Verify opening with wrong key fails closed
        let wrong_key = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        assert!(ConversationStore::open(&db_path, wrong_key).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_windows_profile_has_no_developer_services_paths_or_voice_selection() {
        let s = AppSettings::new(Arc::new(InMemorySettings::new()));
        let cfg = s.local_engine_launch_config();
        assert!(s.configured_service_instances().is_empty());
        assert!(s.local_voice_model().is_empty());
        assert!(cfg.selected_local_model_id.is_empty() && cfg.model_folders.is_empty());
        assert!(cfg.server_exe_path.is_empty() && cfg.external_url.is_empty());
        assert!(cfg.external_api_key.is_empty() && cfg.lan_api_key.is_empty());
        assert!(!cfg.share_on_lan && !s.is_full_access_mode() && !s.is_root_access_enabled());
        assert!(!s.is_daemon_enabled() && !s.update_check_enabled());
    }

    #[test]
    fn dedicated_voice_settings_reopen_without_changing_chat() {
        let store = Arc::new(InMemorySettings::new());
        let s = AppSettings::new(store.clone());
        let chat = s.current_service_id();
        let config = s.local_engine_launch_config();
        let default_persona = s.voice_agent_persona();
        assert!(s.local_voice_model().is_empty());
        s.set_local_voice_model(r"C:\Models\sample.gguf");
        s.set_voice_agent_persona("Keep it short. Ask before acting.");
        let next = AppSettings::new(store);
        assert_eq!(next.current_service_id(), chat);
        assert_eq!(next.local_engine_launch_config(), config);
        assert_eq!(next.local_voice_model(), r"C:\Models\sample.gguf");
        assert_eq!(
            next.voice_agent_persona(),
            "Keep it short. Ask before acting."
        );
        next.set_local_voice_model("");
        assert!(s.local_voice_model().is_empty());
        assert_eq!(
            next.voice_agent_persona(),
            "Keep it short. Ask before acting."
        );
        next.set_voice_agent_persona(" ");
        assert_eq!(next.voice_agent_persona(), default_persona);
    }

    #[test]
    fn memory_store_enforces_50_entry_cap_and_evicts_lowest_hit_count() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = MemoryStore::new(settings);

        for i in 0..50 {
            let k = format!("k{i}");
            store.store(&k, &format!("fact {i}"), MemoryCategory::General, None);
            if i != 7 {
                store.reinforce(&k);
            }
        }
        // k7 has hit_count = 1; all others have hit_count = 2. Adding k50 should evict k7.
        store.store("k50", "fact 50", MemoryCategory::Learning, Some("chat"));

        let all = store.get_all_memories();
        assert_eq!(all.len(), 50);
        assert!(!all.iter().any(|m| m.key == "k7"));
        assert!(all.iter().any(|m| m.key == "k50"));

        let evicted = store.get_evicted_memories();
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].key, "k7");
    }

    #[test]
    fn cron_rejects_zero_and_negative_steps_without_hanging() {
        assert!(CronExpression::parse("*/0 * * * *").is_err());
        assert!(CronExpression::parse("*/-2 * * * *").is_err());
        let valid = CronExpression::parse("0 9 * * 1-5").expect("valid cron");
        let next = valid.next_fire_after(1_700_000_000_000).expect("next fire");
        assert!(next > 1_700_000_000_000);
    }

    #[test]
    fn import_preserves_scheduling_enabled_default_true_when_omitted() {
        let src_settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        src_settings.set_soul_text("Custom Soul");

        let mut sections = BTreeSet::new();
        sections.insert(ImportSection::Soul);
        let blob = export_to_json(&src_settings, None, &sections).unwrap();

        let dst_settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut import_sections = BTreeSet::new();
        import_sections.insert(ImportSection::Soul);
        import_sections.insert(ImportSection::Scheduling);
        import_from_json(&dst_settings, None, &blob, &import_sections).unwrap();

        assert_eq!(dst_settings.soul_text(), "Custom Soul");
        assert!(dst_settings.is_scheduling_enabled());
    }

    #[test]
    fn db_migrates_v2_schema_to_v3_and_persists_pinned_and_folder() {
        let dir = temp_dir("gestu-v2-to-v3");
        let db_path = dir.join("conversations.db");
        let hex_key = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

        // Build an encrypted v2 database (without pinned / folderId columns).
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(&format!(
                "PRAGMA key = \"x'{hex_key}'\";
                 PRAGMA cipher_compatibility = 4;
                 CREATE TABLE conversationEntity (
                     id TEXT NOT NULL PRIMARY KEY,
                     title TEXT NOT NULL,
                     type TEXT NOT NULL,
                     createdAt INTEGER NOT NULL,
                     updatedAt INTEGER NOT NULL,
                     shellTranscriptJson TEXT NOT NULL
                 );
                 CREATE TABLE messageEntity (
                     conversationId TEXT NOT NULL,
                     orderIndex INTEGER NOT NULL,
                     messageJson TEXT NOT NULL,
                     PRIMARY KEY (conversationId, orderIndex)
                 );
                 PRAGMA user_version = 2;"
            ))
            .unwrap();
            conn.execute(
                "INSERT INTO conversationEntity (id, title, type, createdAt, updatedAt, shellTranscriptJson)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params!["c1", "Legacy Chat", "chat", 100i64, 200i64, "[]"],
            )
            .unwrap();
        }

        // Open via ConversationStore -> safe ALTER TABLE migration to v3 preserving existing row.
        let store = ConversationStore::open(&db_path, hex_key).expect("open & migrate v2->v3");
        let c1 = store.get_conversation("c1").unwrap().expect("c1 exists");
        assert!(!c1.pinned);
        assert_eq!(c1.folder_id, None);

        store.set_conversation_pinned("c1", true).unwrap();
        store
            .set_conversation_folder("c1", Some("folder-work"))
            .unwrap();

        let mut c2 = Conversation::new("c2", "Newer Unpinned", 500);
        c2.folder_id = Some("folder-home".into());
        store.upsert_conversation(&c2).unwrap();

        let list = store.list_conversations().unwrap();
        assert_eq!(list.len(), 2);
        // Pinned conversation comes first even though c2 has newer updated_at.
        assert_eq!(list[0].id, "c1");
        assert!(list[0].pinned);
        assert_eq!(list[0].folder_id.as_deref(), Some("folder-work"));
        assert_eq!(list[1].id, "c2");
        assert!(!list[1].pinned);
        assert_eq!(list[1].folder_id.as_deref(), Some("folder-home"));

        store.set_conversation_folder("c1", None).unwrap();
        assert_eq!(
            store.get_conversation("c1").unwrap().unwrap().folder_id,
            None
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_folders_local_launch_config_and_p0_flags_roundtrip() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));

        // Folders CRUD
        assert!(settings.folders().is_empty());
        settings.upsert_folder(ConversationFolder {
            id: "f1".into(),
            name: "Work".into(),
            color_hex: "#4A90E2".into(),
        });
        settings.upsert_folder(ConversationFolder {
            id: "f2".into(),
            name: "Personal".into(),
            color_hex: "#50E3C2".into(),
        });
        assert_eq!(settings.folders().len(), 2);
        assert!(settings.delete_folder("f1"));
        assert_eq!(settings.folders().len(), 1);
        assert_eq!(settings.folders()[0].id, "f2");

        // LocalEngineLaunchConfig normalization & persistence
        let def = settings.local_engine_launch_config();
        assert_eq!(def.gpu_layers, 99);
        assert_eq!(def.vram_headroom_mb, 1_536);
        assert!(def.flash_attn);
        assert_eq!(def.kv_cache_quant, "q8_0");

        let custom = LocalEngineLaunchConfig {
            selected_local_model_id: "  qwen3-8b.gguf ".into(),
            gpu_layers: -5,
            vram_headroom_mb: 99_999,
            threads: 999,
            ctx_size: 16_384,
            flash_attn: false,
            kv_cache_quant: "Q4_0".into(),
            kv_cache_in_ram: true,
            moe_cpu_layers: 16,
            ram_cache_mb: 99_999,
            cache_reuse: 512,
            mmproj_path: " C:\\models\\mmproj.gguf ".into(),
            external_url: " http://127.0.0.1:8080 ".into(),
            external_api_key: " gestu-lan-secret ".into(),
            server_exe_path: " C:\\llama\\llama-server.exe ".into(),
            share_on_lan: true,
            lan_api_key: " gestu-lan-hostkey ".into(),
            idle_unload_minutes: 30,
            model_folders: vec![r" E:\Models\ ".into(), r"e:\models".into(), "  ".into()],
        };
        let saved = settings.set_local_engine_launch_config(&custom);
        assert_eq!(saved.external_api_key, "gestu-lan-secret");
        assert!(saved.share_on_lan);
        assert_eq!(saved.lan_api_key, "gestu-lan-hostkey");
        assert_eq!(saved.selected_local_model_id, "qwen3-8b.gguf");
        assert_eq!(saved.model_folders, vec![r"E:\Models".to_string()]);
        assert_eq!(
            saved.gpu_layers,
            LocalEngineLaunchConfig::DEFAULT_GPU_LAYERS
        );
        assert_eq!(
            saved.vram_headroom_mb,
            LocalEngineLaunchConfig::MAX_VRAM_HEADROOM_MB
        );
        assert_eq!(saved.threads, LocalEngineLaunchConfig::MAX_THREADS);
        assert_eq!(saved.kv_cache_quant, "q4_0");
        assert!(saved.kv_cache_in_ram);
        assert_eq!(
            saved.ram_cache_mb,
            LocalEngineLaunchConfig::MAX_RAM_CACHE_MB
        );
        assert_eq!(settings.local_engine_launch_config(), saved);

        // Kotlin field alias interop
        let kotlin_json = r#"{"gpuLayers":40,"flashAttentionEnabled":false,"kvCacheQuantType":"f16","cacheReuseTokens":128,"externalServerUrl":"http://127.0.0.1:9090","serverExecutablePath":"llama-server.exe"}"#;
        let parsed: LocalEngineLaunchConfig = serde_json::from_str(kotlin_json).unwrap();
        assert_eq!(parsed.gpu_layers, 40);
        assert!(!parsed.flash_attn);
        assert_eq!(parsed.kv_cache_quant, "f16");
        assert_eq!(parsed.cache_reuse, 128);
        assert_eq!(parsed.external_url, "http://127.0.0.1:9090");
        assert_eq!(parsed.server_exe_path, "llama-server.exe");

        settings.reset_local_engine_launch_config();
        assert_eq!(
            settings.local_engine_launch_config(),
            LocalEngineLaunchConfig::default()
        );

        // P0 flags & shared_folders_primary promote helper
        assert!(!settings.total_privacy_mode());
        settings.set_total_privacy_mode(true);
        assert!(settings.total_privacy_mode());

        settings.set_read_replies_aloud(true);
        settings.set_tts_voice("Microsoft David Desktop");
        settings.set_tts_speed(9.0);
        settings.set_tts_pitch(0.1);
        settings.set_dry_run_mode(true);
        settings.set_first_night_completed(true);
        settings.set_custom_canvas_hex("#112233");

        assert!(settings.read_replies_aloud());
        assert_eq!(settings.tts_voice(), "Microsoft David Desktop");
        assert_eq!(settings.tts_speed(), 2.0);
        assert_eq!(settings.tts_pitch(), 0.5);
        assert!(settings.dry_run_mode());
        assert!(settings.first_night_completed());
        assert_eq!(settings.custom_canvas_hex(), "#112233");

        settings.set_shared_folders(&[
            SharedFolderConfig {
                path: r"C:\Alpha".into(),
                read_only: false,
            },
            SharedFolderConfig {
                path: r"C:\Beta".into(),
                read_only: true,
            },
        ]);
        assert_eq!(settings.shared_folders_primary().unwrap().path, r"C:\Alpha");
        assert!(settings.promote_shared_folder_primary(r"C:\beta\"));
        assert_eq!(settings.shared_folders_primary().unwrap().path, r"C:\Beta");
        assert!(!settings.promote_shared_folder_primary(r"C:\Missing"));
    }

    #[test]
    fn daily_memory_log_store_appends_searches_and_enforces_bounds() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let log = DailyMemoryLogStore::new(settings);

        let day1 = 1_700_000_000_000i64;
        let day5 = day1 + 4 * 86_400_000;
        log.append(
            "Migrated SQLCipher schema to v3",
            &["Rust".into(), "db".into(), "rust".into()],
            Some(day1),
        );
        log.append(
            "Shipped Windows TTS voice picker",
            &["windows".into(), "tts".into()],
            Some(day5),
        );

        let hits = log.search("sqlcipher db", None, 10, Some(day5));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].tags, vec!["rust", "db"]);

        let recent = log.recent(2, 10, Some(day5));
        assert_eq!(recent.len(), 1);
        assert!(recent[0].content.contains("TTS"));

        // Content capped at MAX_DAILY_LOG_ENTRY_CHARS and list capped at MAX_DAILY_LOG_ENTRIES
        let long_entry = log.append(&"x".repeat(900), &[], Some(day5));
        assert_eq!(
            long_entry.content.chars().count(),
            MAX_DAILY_LOG_ENTRY_CHARS
        );

        log.clear();
        for i in 0..(MAX_DAILY_LOG_ENTRIES + 15) {
            log.append(&format!("entry-{i}"), &[], Some(day5 + i as i64));
        }
        let all = log.get_all();
        assert_eq!(all.len(), MAX_DAILY_LOG_ENTRIES);
        assert_eq!(all.first().unwrap().content, "entry-15");
    }

    #[test]
    fn memory_consent_classifier_enforces_all_four_rules() {
        let req = MemoryWriteRequest {
            tool: MemoryWriteTool::Store,
            key: "pref_editor".into(),
            content: "I prefer concise bullet points".into(),
            category: MemoryCategory::Preference,
            source: None,
        };

        // 1. Disabled memory refuses
        assert_eq!(
            MemoryConsentClassifier::classify(&req, &[], false, false, None),
            MemoryWriteDecision::Refuse(MemoryConsentClassifier::CODE_MEMORY_DISABLED)
        );

        // 2. Exact re-store skips without prompting
        let existing = vec![MemoryEntry {
            key: "pref_editor".into(),
            content: "I prefer concise bullet points".into(),
            created_at: 1,
            updated_at: 1,
            category: MemoryCategory::Preference,
            hit_count: 1,
            source: Some("chat".into()),
        }];
        assert_eq!(
            MemoryConsentClassifier::classify(&req, &existing, true, false, None),
            MemoryWriteDecision::Skip
        );

        // 3. Explicit user-stated typed span auto-writes
        let typed = UserTurnContext {
            text: Some("Remember that I prefer concise bullet points.".into()),
            origin: Some(UserTextOrigin::Typed),
            has_attachments: false,
            has_ui_submission: false,
        };
        assert_eq!(
            MemoryConsentClassifier::classify(&req, &[], true, false, Some(&typed)),
            MemoryWriteDecision::Write
        );

        // Negated clause must NOT auto-write
        let negated = UserTurnContext {
            text: Some("Please never assume I prefer concise bullet points.".into()),
            origin: Some(UserTextOrigin::Typed),
            has_attachments: false,
            has_ui_submission: false,
        };
        assert_eq!(
            MemoryConsentClassifier::classify(&req, &[], true, false, Some(&negated)),
            MemoryWriteDecision::Ask
        );

        // Pasted text is ineligible for auto-write -> Ask interactive / Queue unattended
        let pasted = UserTurnContext {
            text: Some("I prefer concise bullet points.".into()),
            origin: Some(UserTextOrigin::Pasted),
            has_attachments: false,
            has_ui_submission: false,
        };
        assert_eq!(
            MemoryConsentClassifier::classify(&req, &[], true, false, Some(&pasted)),
            MemoryWriteDecision::Ask
        );
        assert_eq!(
            MemoryConsentClassifier::classify(&req, &[], true, true, Some(&pasted)),
            MemoryWriteDecision::Queue
        );

        // Queue store round-trip
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let queue = MemoryConsentQueueStore::new(settings);
        let p = queue
            .enqueue("pref_editor", "concise", MemoryCategory::Preference)
            .unwrap();
        assert_eq!(queue.list().len(), 1);
        assert!(queue.remove(&p.id));
        assert!(queue.list().is_empty());
    }

    #[test]
    fn email_provider_presets_and_encrypted_account_store_roundtrip() {
        let gmail = detect_email_provider("User@Gmail.com").expect("gmail preset");
        assert_eq!(gmail.imap_host, "imap.gmail.com");
        assert_eq!(gmail.imap_port, 993);
        assert!(gmail.imap_use_tls);
        assert_eq!(gmail.smtp_host, "smtp.gmail.com");
        assert_eq!(gmail.smtp_port, 587);
        assert!(gmail.smtp_use_starttls);

        let outlook = detect_email_provider("a@outlook.com").expect("outlook");
        assert_eq!(outlook.imap_host, "outlook.office365.com");
        assert_eq!(
            detect_email_provider("a@icloud.com").unwrap().imap_host,
            "imap.mail.me.com"
        );
        assert_eq!(
            detect_email_provider("a@yahoo.com").unwrap().imap_host,
            "imap.mail.yahoo.com"
        );
        assert_eq!(
            detect_email_provider("a@fastmail.com").unwrap().imap_host,
            "imap.fastmail.com"
        );

        let zoho = detect_email_provider("a@zoho.com").expect("zoho");
        assert_eq!(zoho.smtp_port, 465);
        assert!(!zoho.smtp_use_starttls);

        let proton = detect_email_provider("a@proton.me").expect("proton");
        assert_eq!(proton.imap_host, "127.0.0.1");
        assert!(!proton.imap_use_tls);
        assert!(!proton.smtp_use_starttls);

        assert!(detect_email_provider("a@custom-corp.example").is_none());
        assert!(!EmailProviderPreset::smtp_use_starttls_for(465));
        assert!(EmailProviderPreset::smtp_use_starttls_for(587));
        assert!(!EmailProviderPreset::imap_use_tls_for(143));
        assert!(EmailProviderPreset::imap_use_tls_for(993));

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = EmailAccountStore::new(settings.clone());

        let acc1 = store.upsert(EmailAccountConfig {
            id: String::new(),
            label: "Primary".into(),
            email: "me@gmail.com".into(),
            username: "me@gmail.com".into(),
            password: "super-secret-app-pw".into(),
            provider: "Gmail".into(),
            imap_host: "imap.gmail.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.gmail.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            is_default: false,
        });
        assert!(
            acc1.is_default,
            "first account becomes default automatically"
        );

        let redacted = store.list_redacted();
        assert_eq!(redacted.len(), 1);
        assert!(redacted[0].has_password);
        let serialized_summary = serde_json::to_string(&redacted).unwrap();
        assert!(!serialized_summary.contains("super-secret-app-pw"));

        let acc2 = store.upsert(EmailAccountConfig {
            id: String::new(),
            label: "Work".into(),
            email: "work@fastmail.com".into(),
            username: "work@fastmail.com".into(),
            password: "pw2".into(),
            provider: "Fastmail".into(),
            imap_host: "imap.fastmail.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.fastmail.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            is_default: true,
        });
        assert_eq!(store.default_account().unwrap().id, acc2.id);
        assert!(store.remove(&acc2.id));
        assert_eq!(store.default_account().unwrap().id, acc1.id);

        // Skills enable/disable persistence
        assert!(settings.is_skill_enabled("code-review"));
        settings.set_skill_enabled("code-review", false);
        assert!(!settings.is_skill_enabled("code-review"));
        settings.set_skill_enabled("code-review", true);
        assert!(settings.is_skill_enabled("code-review"));
    }

    #[test]
    fn daily_focus_store_enforces_rules_caps_and_completed_today() {
        use chrono::{Local, TimeZone};

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = DailyFocusStore::new(settings.clone());

        // Blank and whitespace-only rejected
        assert_eq!(store.add("   \n\t "), Err(DailyFocusError::BlankText));

        // Text length > 180 rejected; exact 180 (including multi-byte Unicode) accepted
        let too_long = "a".repeat(MAX_DAILY_FOCUS_TEXT_LEN + 1);
        assert_eq!(
            store.add(&too_long),
            Err(DailyFocusError::TextTooLong {
                max: MAX_DAILY_FOCUS_TEXT_LEN,
                actual: MAX_DAILY_FOCUS_TEXT_LEN + 1,
            })
        );
        let exact_180 = format!("  {}  ", "é".repeat(MAX_DAILY_FOCUS_TEXT_LEN));
        let added_180 = store
            .add_at(&exact_180, 1_700_000_000_000)
            .expect("180 chars ok");
        assert_eq!(added_180.text.chars().count(), MAX_DAILY_FOCUS_TEXT_LEN);
        assert!(store.remove(&added_180.id));
        assert!(!store.remove("nonexistent-id"));

        // Local calendar dates (yesterday vs today) — no auto-reset at midnight!
        let day1_ms = 1_710_000_000_000i64;
        let day2_early_ms = day1_ms + 86_400_000;
        let day2_late_ms = day2_early_ms + 3_600_000;
        let day1_ymd = Local
            .timestamp_millis_opt(day1_ms)
            .single()
            .unwrap()
            .format("%Y-%m-%d")
            .to_string();
        let day2_ymd = Local
            .timestamp_millis_opt(day2_early_ms)
            .single()
            .unwrap()
            .format("%Y-%m-%d")
            .to_string();
        assert_ne!(day1_ymd, day2_ymd);

        let a = store.add_at("  Ship wave 1  ", day1_ms).unwrap();
        let b = store.add_at("Write tests", day1_ms + 1000).unwrap();
        let c = store
            .add_at("Carry-over open item", day1_ms + 2000)
            .unwrap();
        assert_eq!(a.text, "Ship wave 1");

        // Toggle `a` completed on day1, `b` completed on day2 early, plus a 3rd item completed day2 late
        let d = store.add_at("Late day2 item", day2_early_ms).unwrap();
        let a_done = store.toggle_at(&a.id, day1_ms + 5000).unwrap().unwrap();
        assert!(a_done.completed);
        assert_eq!(a_done.completed_at_ms, Some(day1_ms + 5000));

        store.toggle_at(&b.id, day2_early_ms).unwrap().unwrap();
        store.toggle_at(&d.id, day2_late_ms).unwrap().unwrap();

        // Carry-over open item from day1 is still open on day2 (no midnight reset)
        let open = store.open_items();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, c.id);

        // completed_today filters by local date and sorts newest-first
        let done_day2 = store.completed_today(&day2_ymd);
        assert_eq!(done_day2.len(), 2);
        assert_eq!(done_day2[0].id, d.id);
        assert_eq!(done_day2[1].id, b.id);
        assert_eq!(store.completed_today(&day1_ymd).len(), 1);

        // Clear completed removes only completed items
        assert_eq!(store.clear_completed(), 3);
        assert_eq!(store.list_all().len(), 1);
        assert_eq!(store.open_items().len(), 1);

        // Fill up to 50 unfinished items
        for i in 1..MAX_UNFINISHED_DAILY_FOCUS {
            store
                .add_at(&format!("Task {i}"), day2_late_ms + i as i64)
                .expect("within 50 open limit");
        }
        assert_eq!(store.open_items().len(), MAX_UNFINISHED_DAILY_FOCUS);

        // 51st unfinished item is rejected
        assert_eq!(
            store.add_at("Overflow", day2_late_ms + 999),
            Err(DailyFocusError::UnfinishedLimitReached {
                max: MAX_UNFINISHED_DAILY_FOCUS
            })
        );

        // Completing one allows adding one, and then re-opening the completed one hits the cap!
        store.toggle_at(&c.id, day2_late_ms + 1000).unwrap();
        let replacement = store.add_at("Replacement", day2_late_ms + 1001).unwrap();
        assert_eq!(store.open_items().len(), MAX_UNFINISHED_DAILY_FOCUS);
        assert_eq!(
            store.toggle_at(&c.id, day2_late_ms + 1002),
            Err(DailyFocusError::UnfinishedLimitReached {
                max: MAX_UNFINISHED_DAILY_FOCUS
            })
        );
        // Removing replacement lets us re-open `c`
        assert!(store.remove(&replacement.id));
        let reopened = store
            .toggle_at(&c.id, day2_late_ms + 1003)
            .unwrap()
            .unwrap();
        assert!(!reopened.completed);
        assert_eq!(reopened.completed_at_ms, None);

        // Android JSON alias compatibility
        settings.put_string(
            settings::KEY_DAILY_FOCUS_ITEMS,
            r#"[{"id":"k1","text":"From Android","createdAtEpochMs":100,"isCompleted":true,"completedAtEpochMs":200}]"#,
        );
        let parsed = store.list_all();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "k1");
        assert!(parsed[0].completed);
        assert_eq!(parsed[0].created_at_ms, 100);
        assert_eq!(parsed[0].completed_at_ms, Some(200));
    }

    #[test]
    fn saved_apps_store_newest_first_update_and_30_cap() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = SavedAppsStore::new(settings);

        assert!(store.list().is_empty());

        let first = store.save_or_update(SavedInteractiveApp {
            id: String::new(),
            title: "  ".into(),
            category: " ".into(),
            description: "  Demo desc ".into(),
            node_json: r#"{"type":"text","content":"hi"}"#.into(),
            widget_html: Some("<div>Hello</div>".into()),
            created_at_ms: 1000,
            updated_at_ms: 1000,
        });
        assert!(first.id.starts_with("app_"));
        assert_eq!(first.title, "Interactive App");
        assert_eq!(first.category, "App");
        assert_eq!(first.description, "Demo desc");
        assert_eq!(store.get(&first.id), Some(first.clone()));

        // Insert 35 apps -> cap at 30, newest-first
        for i in 1..=35 {
            store.save_or_update(SavedInteractiveApp {
                id: format!("id-{i}"),
                title: format!("App {i}"),
                category: "Tools".into(),
                description: String::new(),
                node_json: "{}".into(),
                widget_html: None,
                created_at_ms: 2000 + i,
                updated_at_ms: 2000 + i,
            });
        }
        let all = store.list();
        assert_eq!(all.len(), MAX_SAVED_INTERACTIVE_APPS);
        assert_eq!(all[0].id, "id-35");
        assert_eq!(all.last().unwrap().id, "id-6");
        assert!(
            store.get(&first.id).is_none(),
            "oldest app must be evicted past cap"
        );

        // Updating an existing item moves it to front and preserves created_at_ms when omitted (0)
        let updated = store.save_or_update(SavedInteractiveApp {
            id: "id-10".into(),
            title: "App 10 v2".into(),
            category: "Dashboards".into(),
            description: "Updated".into(),
            node_json: r#"{"v":2}"#.into(),
            widget_html: None,
            created_at_ms: 0,
            updated_at_ms: 9999,
        });
        assert_eq!(updated.created_at_ms, 2010);
        assert_eq!(updated.updated_at_ms, 9999);
        assert_eq!(store.list()[0].id, "id-10");
        assert_eq!(store.list().len(), MAX_SAVED_INTERACTIVE_APPS);

        assert!(store.remove("id-10"));
        assert!(!store.remove("id-10"));
        assert_eq!(store.list().len(), MAX_SAVED_INTERACTIVE_APPS - 1);
    }

    #[test]
    fn response_stat_backward_compat_ring_buffer_and_local_runtime_settings() {
        // Legacy JSON missing cache_hit_tokens, cache_miss_tokens, tokens_per_second
        let legacy_json = r#"{"serviceId":"openai","modelId":"gpt-4o","inputTokens":120,"outputTokens":45,"durationMs":900,"timestampEpochMs":1700000000000}"#;
        let legacy: ResponseStat = serde_json::from_str(legacy_json).expect("legacy stat parses");
        assert_eq!(legacy.cache_hit_tokens, 0);
        assert_eq!(legacy.cache_miss_tokens, 0);
        assert_eq!(legacy.tokens_per_second, None);

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        assert!(settings.response_stats().is_empty());

        for i in 0..215i64 {
            settings.append_response_stat(ResponseStat {
                service_id: "local".into(),
                model_id: format!("model-{i}"),
                input_tokens: 100 + i,
                output_tokens: 50 + i,
                duration_ms: 500,
                timestamp_epoch_ms: 1_700_000_000_000 + i,
                cache_hit_tokens: 40,
                cache_miss_tokens: 60,
                tokens_per_second: Some(42.5),
            });
        }
        let stats = settings.response_stats();
        assert_eq!(stats.len(), settings::MAX_RESPONSE_STATS);
        assert_eq!(stats[0].model_id, "model-214", "newest stat must be first");
        assert_eq!(stats[0].cache_hit_tokens, 40);
        assert_eq!(stats[0].cache_miss_tokens, 60);
        assert_eq!(stats[0].tokens_per_second, Some(42.5));
        assert_eq!(stats.last().unwrap().model_id, "model-15");

        settings.clear_response_stats();
        assert!(settings.response_stats().is_empty());

        // Local runtime path helpers
        assert!(settings.basalt_exe_path().is_empty());
        settings.set_basalt_exe_path(r"  C:\adamant\bin\basalt.exe  ");
        assert_eq!(settings.basalt_exe_path(), r"C:\adamant\bin\basalt.exe");

        assert!(settings.safetensors_runtime_cmd().is_empty());
        settings
            .set_safetensors_runtime_cmd("  mistralrs-server.exe --port {port} plain -m {model} ");
        assert_eq!(
            settings.safetensors_runtime_cmd(),
            "mistralrs-server.exe --port {port} plain -m {model}"
        );
    }

    #[test]
    fn db_migrates_v3_to_v4_and_persists_archived_and_pinned_notes() {
        let dir = temp_dir("gestu-v3-to-v4");
        let db_path = dir.join("conversations.db");
        let hex_key = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";

        // Build an encrypted v3 database (with pinned & folderId, without archived & pinnedNotes)
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(&format!(
                "PRAGMA key = \"x'{hex_key}'\";
                 PRAGMA cipher_compatibility = 4;
                 CREATE TABLE conversationEntity (
                     id TEXT NOT NULL PRIMARY KEY,
                     title TEXT NOT NULL,
                     type TEXT NOT NULL,
                     createdAt INTEGER NOT NULL,
                     updatedAt INTEGER NOT NULL,
                     shellTranscriptJson TEXT NOT NULL,
                     pinned INTEGER NOT NULL DEFAULT 0,
                     folderId TEXT
                 );
                 CREATE TABLE messageEntity (
                     conversationId TEXT NOT NULL,
                     orderIndex INTEGER NOT NULL,
                     messageJson TEXT NOT NULL,
                     PRIMARY KEY (conversationId, orderIndex)
                 );
                 PRAGMA user_version = 3;"
            ))
            .unwrap();
            conn.execute(
                "INSERT INTO conversationEntity (id, title, type, createdAt, updatedAt, shellTranscriptJson, pinned, folderId)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params!["c1", "Existing V3 Chat", "chat", 100i64, 200i64, "[]", 1i64, "f1"],
            )
            .unwrap();
        }

        let store = ConversationStore::open(&db_path, hex_key).expect("open & migrate v3->v4");
        let c1 = store.get_conversation("c1").unwrap().expect("c1 exists");
        assert!(c1.pinned);
        assert_eq!(c1.folder_id.as_deref(), Some("f1"));
        assert!(!c1.archived);
        assert_eq!(c1.pinned_notes, "");

        store.set_conversation_archived("c1", true).unwrap();
        store
            .set_pinned_notes("c1", "Remember: deploy on Friday")
            .unwrap();
        assert_eq!(
            store.get_pinned_notes("c1").unwrap(),
            "Remember: deploy on Friday"
        );
        assert_eq!(store.get_pinned_notes("missing").unwrap(), "");

        let list = store.list_conversations().unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].archived);
        assert_eq!(list[0].pinned_notes, "Remember: deploy on Friday");

        // Re-opening is idempotent and preserves values
        drop(store);
        let reopened = ConversationStore::open(&db_path, hex_key).expect("reopen v4");
        let c1_again = reopened.get_conversation("c1").unwrap().unwrap();
        assert!(c1_again.archived);
        assert_eq!(c1_again.pinned_notes, "Remember: deploy on Friday");

        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
