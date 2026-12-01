pub mod chrome;
pub mod debug_server;
pub mod elevation;
pub mod host;
pub mod hotkey;
pub mod job_object;
pub mod registry;
pub mod scheduler;
pub mod single_instance;
pub mod stt;
pub mod tray;
pub mod tts;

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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, Ordering};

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
        assert!(dup.is_err(), "exclusive share_mode(0) must reject duplicate open");

        drop(guard);
        assert!(!lock_path.exists(), "instance.lock must be cleaned up on drop");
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
        assert_eq!(primaries, 1, "exactly one concurrent launch must become primary");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toast_xml_escaping_neutralizes_xml_and_powershell_injection() {
        let escaped = crate::tray::escape_xml("A & B <tag> \"q\" 's'\x00\x07\n\t");
        assert_eq!(escaped, "A &amp; B &lt;tag&gt; &quot;q&quot; &apos;s&apos;\n\t");

        let script = crate::tray::build_toast_script(
            "Title</text><text>Injected' ; Start-Process calc #",
            "Body & <script> \"x\" 'y'",
        );
        assert!(script.contains("Title&lt;/text&gt;&lt;text&gt;Injected&apos; ; Start-Process calc #"));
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
        while ticks.load(Ordering::SeqCst) == 0 && start.elapsed() < std::time::Duration::from_secs(1) {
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
        while !done.load(Ordering::SeqCst) && wait_start.elapsed() < std::time::Duration::from_secs(1) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(done.load(Ordering::SeqCst), "tray poll loop must exit promptly on shutdown");
        let _ = joiner.join();
    }

    #[tokio::test]
    async fn tts_rate_pitch_mapping_script_escaping_and_voice_listing() {
        use crate::tts::{
            WindowsTts, build_tts_speak_script, pitch_to_ssml_percent, speed_to_sapi_rate,
        };

        assert_eq!(speed_to_sapi_rate(0.5), -10);
        assert_eq!(speed_to_sapi_rate(1.0), 0);
        assert_eq!(speed_to_sapi_rate(2.0), 10);
        assert_eq!(speed_to_sapi_rate(f32::NAN), 0);

        assert_eq!(pitch_to_ssml_percent(0.5), -25);
        assert_eq!(pitch_to_ssml_percent(1.0), 0);
        assert_eq!(pitch_to_ssml_percent(2.0), 50);

        let plain = build_tts_speak_script("It's working!", Some("David's Voice"), 1.5, 1.0);
        assert!(plain.contains("$synth.Rate = 5;"));
        assert!(plain.contains("SelectVoice('David''s Voice')"));
        assert!(plain.contains("$synth.Speak('It''s working!')"));

        let ssml = build_tts_speak_script("A & <B> 'C'", None, 1.0, 1.4);
        assert!(ssml.contains("SpeakSsml"));
        assert!(ssml.contains("pitch=\"+20%\""));
        assert!(ssml.contains("A &amp; &lt;B&gt; &apos;C&apos;"));

        let tts = WindowsTts::new();
        assert!(!tts.is_speaking());
        tts.stop();
        assert!(tts.speak("   ", None, 1.0, 1.0).await.is_err());

        // Real Windows SAPI voice enumeration should succeed cleanly on Windows.
        let voices = tts.list_voices().await.expect("list Windows SAPI voices");
        assert!(
            !voices.is_empty(),
            "Windows should report at least one enabled SAPI voice"
        );
    }

    #[tokio::test]
    async fn stt_line_parsing_error_classification_and_stop_lifecycle() {
        use crate::stt::{SttEvent, WindowsStt, classify_stt_stderr, parse_stt_stdout_line};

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
        assert_eq!(parse_stt_stdout_line("   "), None);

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
}
