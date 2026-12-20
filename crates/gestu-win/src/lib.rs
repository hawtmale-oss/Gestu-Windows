pub mod chrome;
pub mod debug_server;
pub mod diagnostics;
pub mod elevation;
pub mod file_acl;
pub mod host;
pub mod hotkey;
pub mod job_object;
pub mod registry;
pub mod scheduler;
pub mod single_instance;
pub mod stt;
pub use gestu_voice as speech;
pub mod tray;
pub mod tts;
pub mod updater;

/// Shows a native Win32 error modal dialog so startup or panic failures are never silent under
/// `windows_subsystem = "windows"`.
pub fn show_error_dialog(title: &str, message: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::PCWSTR;

    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let msg_w: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR::from_raw(msg_w.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Whether Windows' "Animation effects" setting is on (`SPI_GETCLIENTAREAANIMATION`). Entrance
/// motion is skipped when the user has turned it off.
pub fn client_area_animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut enabled = windows::core::BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || enabled.as_bool()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use crate::debug_server::{DEBUG_PORT_FILENAME, DebugBridge, DesktopDebugServer};
    use crate::host::{WindowGeometry, WindowsHost};
    use crate::job_object::WindowsJobObject;
    use crate::single_instance::{SingleInstanceOutcome, acquire_or_activate};

    struct MockBridge {
        route: Mutex<String>,
        theme: Mutex<String>,
        quit: AtomicBool,
    }

    impl DebugBridge for MockBridge {
        fn snapshot_state(&self) -> Value {
            json!({
                "ok": true,
                "activeRoute": *self.route.lock().unwrap(),
                "themeMode": *self.theme.lock().unwrap(),
            })
        }
        fn active_route(&self) -> String {
            self.route.lock().unwrap().clone()
        }
        fn navigate(&self, route: &str) -> Result<(), String> {
            *self.route.lock().unwrap() = route.to_string();
            Ok(())
        }
        fn set_theme(&self, theme_name: &str) -> Result<(), String> {
            *self.theme.lock().unwrap() = theme_name.to_string();
            Ok(())
        }
        fn list_conversations(&self) -> Value {
            json!([])
        }
        fn invoke_tool(&self, name: &str, args: Value) -> Value {
            json!({ "ok": true, "tool": name, "args": args })
        }
        fn request_quit(&self) {
            self.quit.store(true, Ordering::SeqCst);
        }
    }

    fn tmp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn host_geometry_roundtrip_and_job_object_creation() {
        let dir = tmp_dir("host_geom");
        let geom = WindowGeometry {
            x: 200.0,
            y: 100.0,
            width: 1280.0,
            height: 820.0,
        };
        WindowsHost::save_window_geometry(&dir, geom);
        let loaded = WindowsHost::load_window_geometry(&dir);
        assert_eq!(loaded, geom);

        for (width, height) in [(356., 341.), (100., 200.)] {
            WindowsHost::save_window_geometry(
                &dir,
                WindowGeometry {
                    width,
                    height,
                    ..geom
                },
            );
            let restored = WindowsHost::load_window_geometry(&dir);
            assert_eq!(restored.width, width.max(WindowGeometry::MIN_WIDTH));
            assert_eq!(restored.height, height.max(WindowGeometry::MIN_HEIGHT));
        }
        let _job = WindowsJobObject::create().expect("Job Object creates cleanly");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn single_instance_activates_primary_on_second_launch() {
        let dir = tmp_dir("single_inst");
        let (first, mut rx1) = acquire_or_activate(&dir);
        let SingleInstanceOutcome::Primary(_guard) = first else {
            panic!("first instance must be primary");
        };

        let (second, _) = acquire_or_activate(&dir);
        assert!(matches!(second, SingleInstanceOutcome::ActivatedExisting));

        let woke = tokio::time::timeout(std::time::Duration::from_secs(2), rx1.recv()).await;
        assert!(woke.is_ok(), "primary should receive activation signal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_instance_uses_exclusive_lock_and_releases_on_drop() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tmp_dir("single_excl");
        let (first, _rx1) = acquire_or_activate(&dir);
        let SingleInstanceOutcome::Primary(guard) = first else {
            panic!("first instance must be primary");
        };

        let lock_path = dir.join("instance.lock");
        assert!(lock_path.is_file(), "instance.lock must exist");

        // Another exclusive open must fail with sharing violation while guard is held.
        let dup = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&lock_path);
        assert!(
            dup.is_err(),
            "exclusive share_mode(0) must reject duplicate open"
        );

        drop(guard);
        assert!(
            !lock_path.exists(),
            "instance.lock must be cleaned up on drop"
        );
        assert!(
            !dir.join("instance.port").exists(),
            "instance.port must be cleaned up on drop"
        );

        let (reacquired, _rx2) = acquire_or_activate(&dir);
        assert!(
            matches!(reacquired, SingleInstanceOutcome::Primary(_)),
            "must reacquire primary after previous guard drops"
        );
        drop(reacquired);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_instance_fallback_does_not_panic_when_lock_file_blocked() {
        let dir = tmp_dir("single_blocked_lock");
        // Pre-create instance.lock as a directory so opening it as a file fails.
        std::fs::create_dir_all(dir.join("instance.lock")).unwrap();

        let (first, _rx1) = acquire_or_activate(&dir);
        let SingleInstanceOutcome::Primary(guard) = first else {
            panic!("first launch must still succeed without panicking");
        };

        // Named Windows mutex still enforces single-instance even when lock_file is unavailable.
        let (second, _rx2) = acquire_or_activate(&dir);
        assert!(matches!(second, SingleInstanceOutcome::ActivatedExisting));

        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_instance_concurrent_launches_elect_single_primary() {
        let dir = tmp_dir("single_concurrent");
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let d = dir.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                let (outcome, _rx) = acquire_or_activate(&d);
                let is_primary = matches!(outcome, SingleInstanceOutcome::Primary(_));
                // Keep primary guard alive briefly so peers observe it.
                std::thread::sleep(std::time::Duration::from_millis(120));
                drop(outcome);
                is_primary
            }));
        }
        let primaries = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|&is_primary| is_primary)
            .count();
        assert_eq!(
            primaries, 1,
            "exactly one concurrent launch must become primary"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toast_xml_escaping_neutralizes_xml_and_powershell_injection() {
        let escaped = crate::tray::escape_xml("A & B <tag> \"q\" 's'\x00\x07\n\t");
        assert_eq!(
            escaped,
            "A &amp; B &lt;tag&gt; &quot;q&quot; &apos;s&apos;\n\t"
        );

        let script = crate::tray::build_toast_script(
            "Title</text><text>Injected' ; Start-Process calc #",
            "Body & <script> \"x\" 'y'",
        );
        assert!(
            script.contains("Title&lt;/text&gt;&lt;text&gt;Injected&apos; ; Start-Process calc #")
        );
        assert!(script.contains("Body &amp; &lt;script&gt; &quot;x&quot; &apos;y&apos;"));
        assert!(!script.contains("</text><text>Injected"));
    }

    #[test]
    fn tray_event_poll_loop_exits_cleanly_on_shutdown() {
        use std::sync::atomic::AtomicUsize;

        let shutdown = Arc::new(AtomicBool::new(false));
        let ticks = Arc::new(AtomicUsize::new(0));
        let s_bg = shutdown.clone();
        let t_bg = ticks.clone();

        let handle = std::thread::spawn(move || {
            crate::tray::run_tray_event_poll_loop(
                &s_bg,
                std::time::Duration::from_millis(10),
                || {
                    t_bg.fetch_add(1, Ordering::SeqCst);
                },
            );
        });

        let start = std::time::Instant::now();
        while ticks.load(Ordering::SeqCst) == 0
            && start.elapsed() < std::time::Duration::from_secs(1)
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(ticks.load(Ordering::SeqCst) >= 1);

        shutdown.store(true, Ordering::SeqCst);
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let done_bg = done.clone();
        let joiner = std::thread::spawn(move || {
            let _ = handle.join();
            done_bg.store(true, Ordering::SeqCst);
        });
        let wait_start = std::time::Instant::now();
        while !done.load(Ordering::SeqCst)
            && wait_start.elapsed() < std::time::Duration::from_secs(1)
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            done.load(Ordering::SeqCst),
            "tray poll loop must exit promptly on shutdown"
        );
        let _ = joiner.join();
    }

    #[tokio::test]
    async fn tts_rate_pitch_mapping_script_escaping_and_voice_listing() {
        use crate::tts::{
            WindowsTts, build_tts_speak_script, build_tts_stdin_payload, pitch_to_ssml_percent,
            sanitize_for_speech, speed_to_sapi_rate,
        };

        assert_eq!(speed_to_sapi_rate(0.5), -10);
        assert_eq!(speed_to_sapi_rate(1.0), 0);
        assert_eq!(speed_to_sapi_rate(2.0), 10);
        assert_eq!(speed_to_sapi_rate(f32::NAN), 0);

        assert_eq!(pitch_to_ssml_percent(0.5), -25);
        assert_eq!(pitch_to_ssml_percent(1.0), 0);
        assert_eq!(pitch_to_ssml_percent(2.0), 50);

        // Script reads from stdin so long utterances (>11.5K chars) never hit Windows 32K cmdline limit
        let plain_script = build_tts_speak_script(Some("David's Voice"), 1.5, 1.0);
        assert!(plain_script.contains("$synth.Rate = 5;"));
        assert!(plain_script.contains("SelectVoice('David''s Voice')"));
        assert!(plain_script.contains("OpenStandardInput()"));
        assert!(plain_script.contains("ReadToEnd()"));
        assert!(plain_script.contains("$synth.Speak($payload)"));
        assert!(
            plain_script.len() < 1024,
            "TTS PS script must remain constant-size regardless of utterance length"
        );

        let ssml_script = build_tts_speak_script(None, 1.0, 1.4);
        assert!(ssml_script.contains("$synth.SpeakSsml($payload)"));

        let ssml_payload = build_tts_stdin_payload("A & <B> 'C'", 1.4);
        assert!(ssml_payload.contains("pitch=\"+20%\""));
        assert!(ssml_payload.contains("A &amp; &lt;B&gt; &apos;C&apos;"));

        let huge_text = "word ".repeat(6000); // 30,000 chars
        let huge_payload = build_tts_stdin_payload(&sanitize_for_speech(&huge_text), 1.0);
        assert!(huge_payload.len() > 25_000);

        // sanitize_for_speech strips gestu-ui, gestu-widget, gestu-art, code fences, markdown URLs & formatting
        let rich_reply = "\
# Morning Briefing

Here is your **summary** with _emphasis_ and `inline_code` plus a [documentation link](https://example.com/secret?a=1).

```gestu-ui
{\"type\":\"card\",\"children\":[{\"type\":\"text\",\"content\":\"JSON SHOULD NOT BE READ\"}]}
```

```gestu-widget
<div><script>alert('NO')</script></div>
```

```gestu-art
<svg viewBox=\"0 0 10 10\"></svg>
```

```rust
fn main() { println!(\"no code\"); }
```

- Check snake_case_name and ~~old~~ items
> Final note ![chart alt](https://img.example.com/1.png)
---
";
        let spoken = sanitize_for_speech(rich_reply);
        assert!(spoken.contains("Morning Briefing"));
        assert!(spoken.contains(
            "Here is your summary with emphasis and inline_code plus a documentation link."
        ));
        assert!(spoken.contains("Check snake_case_name and old items"));
        assert!(spoken.contains("Final note chart alt"));
        assert!(!spoken.contains("JSON SHOULD NOT BE READ"));
        assert!(!spoken.contains("alert("));
        assert!(!spoken.contains("<svg"));
        assert!(!spoken.contains("println!"));
        assert!(!spoken.contains("https://example.com"));
        assert!(!spoken.contains("**"));
        assert!(!spoken.contains("```"));
        assert!(!spoken.contains("  "));

        // Fence-only reply sanitizes to empty string
        assert_eq!(
            sanitize_for_speech("```gestu-ui\n{\"type\":\"text\"}\n```"),
            ""
        );

        // Conversational normalizer fixes bullets, tildes, em/en dashes, tables, units, paths & code
        let choppy_report = "\
### Benchmark Results
- Qwen4 — ~55 tok/s (~$0.027), 29ms latency
- Tested 8–12 iterations via `crates/gestu-app/src/browser_pane.rs` and `Input.dispatchMouseEvent`
| Model | Speed |
| :--- | :--- |
| Bonsai | 70 tok/s |
See https://example.com/raw-url for details.";
        let smooth = crate::tts::prepare_conversational_speech(choppy_report);
        assert!(smooth.contains("Benchmark Results."), "got: {smooth}");
        assert!(
            smooth.contains("about 55 tokens per second"),
            "got: {smooth}"
        );
        assert!(smooth.contains("about $0.027"), "got: {smooth}");
        assert!(smooth.contains("29 milliseconds"), "got: {smooth}");
        assert!(smooth.contains("8 to 12"), "got: {smooth}");
        assert!(smooth.contains("browser pane"), "got: {smooth}");
        assert!(
            smooth.contains("Input dispatch Mouse Event"),
            "got: {smooth}"
        );
        assert!(!smooth.contains('~'), "no raw tildes: {smooth}");
        assert!(!smooth.contains('—'), "no raw em dashes: {smooth}");
        assert!(
            !smooth.contains("| :---"),
            "no markdown table rules: {smooth}"
        );
        assert!(
            !smooth.contains("https://example.com"),
            "no raw URLs: {smooth}"
        );

        let tts = WindowsTts::new();
        assert!(!tts.is_speaking());
        tts.stop();
        assert!(tts.speak("   ", None, 1.0, 1.0).await.is_err());
        assert!(
            tts.speak("```gestu-ui\n{\"type\":\"text\"}\n```", None, 1.0, 1.0)
                .await
                .is_err()
        );

        // Real Windows SAPI voice enumeration should succeed cleanly on Windows.
        let voices = tts.list_voices().await.expect("list Windows SAPI voices");
        assert!(
            !voices.is_empty(),
            "Windows should report at least one enabled SAPI voice"
        );
    }

    #[tokio::test]
    async fn stt_line_parsing_error_classification_and_stop_lifecycle() {
        use crate::stt::{
            SttEvent, WindowsStt, build_stt_dictation_script, classify_stt_stderr,
            parse_stt_stdout_line,
        };

        assert_eq!(
            parse_stt_stdout_line("PARTIAL: hello world"),
            Some(SttEvent::Partial("hello world".into()))
        );
        assert_eq!(
            parse_stt_stdout_line("FINAL: complete sentence"),
            Some(SttEvent::Final("complete sentence".into()))
        );
        assert_eq!(
            parse_stt_stdout_line("ERROR: mic lost"),
            Some(SttEvent::Error("mic lost".into()))
        );
        assert_eq!(parse_stt_stdout_line("STOPPED"), Some(SttEvent::Stopped));
        assert_eq!(parse_stt_stdout_line("LEVEL:64"), Some(SttEvent::Level(64)));
        assert_eq!(parse_stt_stdout_line("LEVEL:0"), None);
        assert_eq!(parse_stt_stdout_line("LEVEL:101"), None);
        assert_eq!(parse_stt_stdout_line("LEVEL:oops"), None);
        assert_eq!(parse_stt_stdout_line("   "), None);

        // Verify generated PS script does NOT starve Register-ObjectEvent under synchronous PS ReadLine
        let script = build_stt_dictation_script();
        assert!(
            !script.contains("Register-ObjectEvent"),
            "STT script must not rely on Register-ObjectEvent (starves under synchronous ReadLine)"
        );
        assert!(script.contains("Add-Type -TypeDefinition"));
        assert!(script.contains("SpeechHypothesized"));
        assert!(script.contains("SpeechRecognized"));
        assert!(script.contains("RecognizeCompleted"));
        assert!(script.contains("PARTIAL:"));
        assert!(script.contains("FINAL:"));
        assert!(script.contains("STOPPED"));
        assert!(script.contains("\"STOP\""));

        let unavailable = classify_stt_stderr("STT_UNAVAILABLE: No recognizer is installed.")
            .expect("error message");
        assert!(unavailable.contains("unavailable"));
        assert!(unavailable.contains("No recognizer"));

        // Verify start/stop lifecycle does not panic even when mic/recognizer is absent.
        let events = Arc::new(Mutex::new(Vec::<SttEvent>::new()));
        let ev_sink = events.clone();
        let stt = WindowsStt::new();
        assert!(!stt.is_listening());
        let start_res = stt.start(Arc::new(move |ev| {
            ev_sink.lock().unwrap().push(ev);
        }));
        assert!(start_res.is_ok(), "STT helper should spawn cleanly");
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        stt.stop();
        assert!(!stt.is_listening());
    }

    #[test]
    fn diagnostics_log_buffer_ring_cap_export_and_tracing_layer() {
        use tracing_subscriber::layer::SubscriberExt;

        use crate::diagnostics::{DiagnosticsLayer, DiagnosticsLogBuffer};

        let buf = DiagnosticsLogBuffer::with_capacity(3);
        assert!(buf.is_empty());
        buf.push("INFO", "gestu::boot", "line-1");
        buf.push("WARN", "gestu::mcp", "line-2");
        buf.push("ERROR", "gestu::llm", "line-3");
        buf.push("DEBUG", "gestu::ui", "line-4");

        let snap = buf.snapshot();
        assert_eq!(snap.len(), 3, "ring buffer must cap at capacity");
        assert_eq!(snap[0].message, "line-2");
        assert_eq!(snap[2].message, "line-4");

        let exported = buf.export_text();
        assert!(exported.contains("[WARN] gestu::mcp: line-2"));
        assert!(exported.contains("[DEBUG] gestu::ui: line-4"));
        assert!(!exported.contains("line-1"));

        buf.clear();
        assert!(buf.is_empty());

        let subscriber = tracing_subscriber::registry().with(DiagnosticsLayer::new(buf.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(server = "local-llama", "engine started");
            tracing::warn!(vram_mb = 512u64, "headroom tight");
        });

        let captured = buf.snapshot();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].level, "INFO");
        assert!(captured[0].message.contains("engine started"));
        assert!(captured[0].message.contains("server=local-llama"));
        assert_eq!(captured[1].level, "WARN");
        assert!(captured[1].message.contains("headroom tight"));
        assert!(captured[1].message.contains("vram_mb=512"));
    }

    #[tokio::test]
    async fn unattended_tool_policy_blocks_destructive_tools_and_honors_elevation() {
        use gestu_crypto::InMemorySettings;
        use gestu_llm::engine::ToolExecutor;
        use gestu_storage::models::ToolCallRecord;
        use gestu_storage::settings::AppSettings;
        use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};
        use gestu_tools::registry::{ToolContext, ToolRegistry};

        use crate::scheduler::UnattendedToolPolicy;

        let dir = tmp_dir("unattended_policy");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: dir.clone(),
            workspace_dir: dir.clone(),
            conversation_id: Some("sched-1".into()),
            unattended: true,
            pinned_notes: Arc::new(Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings.clone())),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });
        let reg = Arc::new(ToolRegistry::new(ctx, gestu_tools::all_builtin_tools()));
        let policy = UnattendedToolPolicy::new(reg, settings.clone());

        // Default: destructive tools hidden from schemas and blocked at execution
        let schemas = policy.tool_schemas();
        assert!(!schemas.iter().any(|s| s.name == "execute_shell_command"));
        assert!(!schemas.iter().any(|s| s.name == "fs_delete"));
        assert!(!schemas.iter().any(|s| s.name == "send_email"));
        assert!(!schemas.iter().any(|s| s.name == "delete_email"));
        assert!(schemas.iter().any(|s| s.name == "calculate"));
        assert!(schemas.iter().any(|s| s.name == "send_notification"));

        let blocked_shell = policy
            .execute_tool(&ToolCallRecord {
                id: "tc-1".into(),
                name: "execute_shell_command".into(),
                arguments: json!({ "command": "Write-Output nope" }).to_string(),
                thought_signature: None,
                responses_reasoning_items: None,
            })
            .await;
        assert!(!blocked_shell.succeeded);
        assert!(blocked_shell.content.contains("unattended ToolPolicy"));

        let allowed_calc = policy
            .execute_tool(&ToolCallRecord {
                id: "tc-2".into(),
                name: "calculate".into(),
                arguments: json!({ "expression": "21 * 2" }).to_string(),
                thought_signature: None,
                responses_reasoning_items: None,
            })
            .await;
        assert!(allowed_calc.succeeded);
        assert!(allowed_calc.content.contains("42"));

        // Elevation via full_access_mode
        settings.set_full_access_mode(true);
        assert!(!policy.is_tool_allowed("send_email"));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        for tool in ["execute_shell_command", "bg_start", "bg_stop"] {
            assert!(!policy.is_tool_allowed(tool));
        }
        assert!(policy.is_tool_allowed("send_email"));
        for name in [
            "create_commitment",
            "complete_commitment",
            "move_email",
            "reply_email",
            "mark_email_read",
            "delete_email",
            "search_contacts",
            "create_contact",
            "delete_contact",
            "search_calendar_events",
            "create_calendar_event",
            "delete_calendar_event",
            "fs_copy",
        ] {
            assert!(!policy.is_tool_allowed(name));
            assert!(!policy.tool_schemas().iter().any(|s| s.name == name));
        }
        assert!(policy.is_tool_allowed("schedule_task"));
        assert!(policy.is_tool_allowed("send_notification"));
        settings.set_full_access_mode(false);

        // Elevation via root_access_enabled + unattended_root_allowed
        settings.set_root_access_enabled(true);
        settings.set_unattended_root_allowed(true);
        assert!(policy.is_tool_allowed("execute_shell_command"));
        settings.set_unattended_root_allowed(false);
        assert!(!policy.is_tool_allowed("execute_shell_command"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unattended_free_never_spends_trial_even_with_cached_credential() {
        use crate::scheduler::build_unattended_candidates_from_settings;
        use gestu_crypto::InMemorySettings;
        use gestu_llm::pro::{FREE_MANAGED_INSTANCE_ID, ProKeyProvisioner, ProManager};
        use gestu_storage::settings::{AppSettings, KEY_FREE_MANAGED_VIRTUAL_KEY};

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let prov = ProKeyProvisioner::new(reqwest::Client::new());
        let pro = ProManager::new(settings.clone(), prov.clone());
        settings.set_configured_service_instances(&[gestu_storage::models::ServiceInstance {
            instance_id: FREE_MANAGED_INSTANCE_ID.into(),
            service_id: "openai-compatible".into(),
        }]);
        settings.set_current_service_id(FREE_MANAGED_INSTANCE_ID);
        let candidates = || build_unattended_candidates_from_settings(&settings, &pro);
        assert!(candidates().is_empty());
        settings.put_string(KEY_FREE_MANAGED_VIRTUAL_KEY, "mock");
        assert!(candidates().is_empty());
        settings.set_total_privacy_mode(true);
        assert!(candidates().is_empty());
        settings.set_total_privacy_mode(false);
        settings.set_current_service_id("other");
        assert!(candidates().is_empty());
    }

    #[test]
    fn unattended_candidates_respect_total_privacy_and_heartbeat_persists_thread() {
        use gestu_crypto::InMemorySettings;
        use gestu_llm::pro::{ProKeyProvisioner, ProManager};
        use gestu_storage::ConversationStore;
        use gestu_storage::models::{Conversation, ServiceInstance};
        use gestu_storage::settings::AppSettings;

        use crate::scheduler::{
            HEARTBEAT_CONVERSATION_ID, build_unattended_candidates_from_settings,
            persist_heartbeat_turn,
        };

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_configured_service_instances(&[
            ServiceInstance {
                instance_id: "openai".into(),
                service_id: "openai".into(),
            },
            ServiceInstance {
                instance_id: "local-ollama".into(),
                service_id: "openai-compatible".into(),
            },
        ]);
        settings.set_instance_base_url("local-ollama", "http://127.0.0.1:11434/v1");
        settings.set_instance_model_id("local-ollama", "qwen3");
        settings.set_instance_model_id("openai", "gpt-4.1");

        let pro = ProManager::new(
            settings.clone(),
            ProKeyProvisioner::new(reqwest::Client::new()),
        );

        let normal = build_unattended_candidates_from_settings(&settings, &pro);
        assert_eq!(normal.len(), 2);

        settings.set_total_privacy_mode(true);
        let private = build_unattended_candidates_from_settings(&settings, &pro);
        assert_eq!(
            private.len(),
            1,
            "Total Privacy Mode must strip remote cloud candidates"
        );
        assert_eq!(private[0].instance_id, "local-ollama");

        // Dedicated Heartbeat conversation persistence
        let dir = tmp_dir("hb_thread");
        let db_path = dir.join("conversations.db");
        let hex_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let db = ConversationStore::open(&db_path, hex_key).expect("open db");

        persist_heartbeat_turn(&db, "Check system", "All systems nominal.", 1000, 1100).unwrap();
        persist_heartbeat_turn(&db, "Check tasks", "No overdue tasks.", 2000, 2100).unwrap();

        let hb = db
            .get_conversation(HEARTBEAT_CONVERSATION_ID)
            .unwrap()
            .expect("heartbeat thread persisted");
        assert_eq!(hb.r#type, Conversation::TYPE_HEARTBEAT);
        assert_eq!(hb.messages.len(), 4);
        assert_eq!(hb.messages[1].content, "All systems nominal.");
        assert_eq!(hb.messages[3].content, "No overdue tasks.");

        // Heartbeat thread stays out of normal chat search listings
        assert!(db.search_conversations("").unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn debug_server_enforces_bearer_auth_and_routes_commands() {
        let dir = tmp_dir("dbg_srv");
        let bridge = Arc::new(MockBridge {
            route: Mutex::new("chat".into()),
            theme: Mutex::new("Dark".into()),
            quit: AtomicBool::new(false),
        });
        let srv = DesktopDebugServer::start(&dir, bridge.clone()).unwrap();
        let port_path = dir.join(DEBUG_PORT_FILENAME);
        assert!(port_path.is_file());

        let base = format!("http://127.0.0.1:{}", srv.port);
        let client = reqwest::Client::new();

        // Missing auth -> 401
        let unauth = client.get(format!("{base}/health")).send().await.unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // Wrong token -> 401
        let bad_auth = client
            .get(format!("{base}/health"))
            .bearer_auth("wrong-token")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_auth.status().as_u16(), 401);

        // Valid token -> 200 & navigate & theme & quit
        let health = client
            .get(format!("{base}/health"))
            .bearer_auth(&srv.token)
            .send()
            .await
            .unwrap();
        assert_eq!(health.status().as_u16(), 200);

        let nav = client
            .post(format!("{base}/navigate"))
            .bearer_auth(&srv.token)
            .json(&json!({ "route": "settings" }))
            .send()
            .await
            .unwrap();
        assert_eq!(nav.status().as_u16(), 200);
        assert_eq!(bridge.active_route(), "settings");

        // All canonical routes accepted (including today, studio, ledger)
        for route in ["chat", "today", "studio", "harness", "ledger", "settings"] {
            let r = client
                .post(format!("{base}/navigate"))
                .bearer_auth(&srv.token)
                .json(&json!({ "route": route }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status().as_u16(), 200, "route '{route}' must be accepted");
            assert_eq!(bridge.active_route(), route);
        }

        // Invalid route rejected with 400
        let bad_nav = client
            .post(format!("{base}/navigate"))
            .bearer_auth(&srv.token)
            .json(&json!({ "route": "nonexistent" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_nav.status().as_u16(), 400);

        let th = client
            .post(format!("{base}/theme"))
            .bearer_auth(&srv.token)
            .json(&json!({ "theme": "FrostIron" }))
            .send()
            .await
            .unwrap();
        assert_eq!(th.status().as_u16(), 200);
        assert_eq!(*bridge.theme.lock().unwrap(), "FrostIron");

        let quit = client
            .post(format!("{base}/quit"))
            .bearer_auth(&srv.token)
            .send()
            .await
            .unwrap();
        assert_eq!(quit.status().as_u16(), 200);
        assert!(bridge.quit.load(Ordering::SeqCst));

        drop(srv);
        assert!(!port_path.exists(), "debug.port must be removed on drop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scheduler_due_commitments_fire_once_and_compute_next_wake() {
        use gestu_crypto::InMemorySettings;
        use gestu_storage::CommitmentStore;
        use gestu_storage::models::CommitmentBasis;
        use gestu_storage::settings::AppSettings;

        use crate::scheduler::{check_due_commitments, next_commitment_wake_epoch_ms};

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let store = CommitmentStore::new(settings);

        let c_due = store.add("Call dentist", 1_000, CommitmentBasis::UserRequest);
        let c_future = store.add("Submit report", 5_000, CommitmentBasis::Promise);

        assert_eq!(next_commitment_wake_epoch_ms(&store), Some(1_000));

        // Disabled commitments setting suppresses notifications without marking notified
        let mut fired_disabled = Vec::new();
        let skipped = check_due_commitments(&store, false, 2_000, |c| {
            fired_disabled.push(c.id.clone());
        });
        assert!(skipped.is_empty());
        assert!(fired_disabled.is_empty());

        // Enabled: only c_due fires at t=2000 and is marked notified
        let mut fired = Vec::new();
        let due = check_due_commitments(&store, true, 2_000, |c| {
            fired.push(c.text.clone());
        });
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, c_due.id);
        assert_eq!(fired, vec!["Call dentist".to_string()]);

        // Re-running at t=2500 must NOT double-fire c_due
        let again = check_due_commitments(&store, true, 2_500, |_| {
            panic!("already-notified commitment must not fire twice");
        });
        assert!(again.is_empty());

        // Next wake now points to c_future
        assert_eq!(next_commitment_wake_epoch_ms(&store), Some(5_000));

        // Completing c_future before due time suppresses it completely
        assert!(store.mark_done(&c_future.id));
        assert_eq!(next_commitment_wake_epoch_ms(&store), None);
        assert!(check_due_commitments(&store, true, 10_000, |_| {}).is_empty());
    }

    #[tokio::test]
    async fn updater_semver_comparison_github_parsing_and_privacy_mode() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        use crate::updater::{
            SemVer, UpdateCheckError, check_for_update_with_options, is_newer_version,
            parse_github_release_json, parse_semver,
        };

        assert_eq!(
            parse_semver("v2.8.3"),
            Some(SemVer {
                major: 2,
                minor: 8,
                patch: 3,
                prerelease: None,
            })
        );
        assert_eq!(
            parse_semver("1.4-rc.2+build9"),
            Some(SemVer {
                major: 1,
                minor: 4,
                patch: 0,
                prerelease: Some("rc.2".into()),
            })
        );
        assert_eq!(parse_semver("not-a-version"), None);

        assert!(is_newer_version("2.8.1", "2.8.2"));
        assert!(is_newer_version("2.8.2", "2.9.0"));
        assert!(is_newer_version("2.8.2", "3.0.0"));
        assert!(is_newer_version("2.8.2-beta.1", "2.8.2-beta.2"));
        assert!(is_newer_version("2.8.2-beta.2", "2.8.2-beta.10"));
        assert!(is_newer_version("2.8.2-rc.1", "2.8.2"));
        assert!(!is_newer_version("2.8.2", "2.8.2"));
        assert!(!is_newer_version("2.8.2", "2.8.1"));
        assert!(!is_newer_version("2.8.2", "2.8.2-rc.1"));

        let release_json = r###"{
            "tag_name": "v2.9.0",
            "html_url": "https://github.com/hawtmale-oss/Gestu-Windows/releases/tag/v2.9.0",
            "body": "## Highlights\n- Today Panel\n- Interactive Studio",
            "assets": [
                {"name": "checksums.txt", "browser_download_url": "https://example.com/checksums.txt"},
                {"name": "Gestu-2.9.0-x64.msi", "browser_download_url": "https://example.com/Gestu-2.9.0-x64.msi"}
            ]
        }"###;
        let parsed = parse_github_release_json(release_json, "2.8.2").expect("parse release");
        assert!(parsed.update_available);
        assert_eq!(parsed.current, "2.8.2");
        assert_eq!(parsed.latest, "2.9.0");
        assert_eq!(
            parsed.msi_asset_url.as_deref(),
            Some("https://example.com/Gestu-2.9.0-x64.msi")
        );
        assert!(parsed.release_notes.contains("Today Panel"));

        let up_to_date = parse_github_release_json(release_json, "2.9.0").expect("same version");
        assert!(!up_to_date.update_available);

        // Mock HTTP server verifying live async check + Total Privacy Mode blocking
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let payload = release_json.to_string();
        let srv = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = reqwest::Client::new();
        let api_url = format!("http://127.0.0.1:{port}/releases/latest");

        // Total Privacy Mode blocks without touching network
        let blocked = check_for_update_with_options(&client, &api_url, "2.8.2", true, true).await;
        assert!(matches!(blocked, Err(UpdateCheckError::PrivacyModeBlocked)));
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // Normal check queries endpoint and parses release
        let res = check_for_update_with_options(&client, &api_url, "2.8.2", false, true)
            .await
            .expect("update check succeeds");
        assert!(res.update_available);
        assert_eq!(res.latest, "2.9.0");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        srv.abort();
    }
}
