pub mod activity;
pub mod agenda;
pub mod background_input;
pub mod browser;
pub mod common;
pub mod control;
pub mod desktop_act;
pub mod desktop_control;
pub mod dispatch;
pub mod documents;
pub mod elevated_broker;
pub mod email;
pub mod gates;
pub mod git;
pub mod git_tools;
pub mod harness;
pub mod hooks;
pub mod injection;
pub mod input_watch;
pub mod lsp;
pub mod mcp;
pub mod patch_tool;
pub mod permission_rules;
pub mod powershell;
pub mod progress;
pub mod ps_ast;
pub mod registry;
pub mod scoped_fs;
pub mod shell_jobs;
pub mod skills;
pub mod som;
pub mod subagent;
pub mod team;
pub mod tool_results;
pub mod tracking;
pub mod turn;
pub mod wic_jpeg;
pub mod win_sandbox;
pub mod windows_device;

use std::sync::Arc;

use registry::Tool;

pub fn all_builtin_tools() -> Vec<Arc<dyn Tool>> {
    let mut tools = Vec::new();
    tools.extend(common::common_tools());
    tools.extend(desktop_control::desktop_control_tools());
    tools.extend(windows_device::windows_device_tools());
    tools.extend(browser::browser_tools());
    tools.extend(scoped_fs::scoped_fs_tools());
    tools.extend(documents::document_tools());
    tools.extend(patch_tool::patch_tools());
    tools.extend(powershell::powershell_tools());
    tools.extend(git_tools::git_tools());
    tools.extend(shell_jobs::shell_job_tools());
    tools.extend(subagent::subagent_tools());
    tools.extend(team::team_tools());
    tools.extend(mcp::manager::mcp_protocol_tools());
    tools.extend(lsp::lsp_tools());
    tools.extend(skills::skill_tools());
    tools.extend(email::email_tools());
    tools.extend(agenda::agenda_tools());
    tools
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use gestu_crypto::InMemorySettings;
    use gestu_storage::models::{McpServerConfig, McpTransportType, SharedFolderConfig};
    use gestu_storage::settings::AppSettings;
    use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::common::{
        encode_url_query_component, fetch_with_validated_redirects, interpret_ddg_response,
        validate_and_resolve_public_url, validate_public_http_url,
    };
    use crate::gates::{ActionConfirmationGate, DestructiveActionType};
    use crate::mcp::manager::{McpServerManager, McpServerStatus};
    use crate::mcp::presets::{import_claude_desktop_config, popular_mcp_servers};
    use crate::mcp::stdio::{MAX_STDERR_LINES, StdioMcpSession};
    use crate::powershell::{encode_powershell_utf16le, read_capped_stream};
    use crate::registry::{AttachToJobFn, ToolContext, ToolRegistry};
    use crate::scoped_fs::ScopedHostFileResolver;

    #[cfg(windows)]
    fn is_process_alive(pid: u32) -> bool {
        use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code).is_ok();
            let _ = CloseHandle(handle);
            ok && code == STILL_ACTIVE.0 as u32
        }
    }

    pub(crate) fn test_context(settings: AppSettings, ws: PathBuf) -> Arc<ToolContext> {
        Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some("conv-1".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        })
    }

    #[tokio::test]
    async fn submit_plan_tool_round_trips_gate_decision() {
        use crate::registry::Tool as _;
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let gates = Arc::new(crate::gates::ConsentGates::new(settings.clone(), None));
        let ws = std::env::temp_dir();
        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some("conv-1".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: Some(gates.clone()),
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });
        let tool = crate::common::SubmitPlanTool;
        let ctx2 = ctx.clone();
        let handle = tokio::spawn(async move {
            tool.execute(json!({ "title": "T", "steps": ["one", "two"] }), &ctx2)
                .await
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        let req = gates.plan.current_pending().expect("plan pending");
        assert_eq!(req.title, "T");
        assert_eq!(req.steps, vec!["one".to_string(), "two".to_string()]);
        assert!(
            gates
                .plan
                .resolve(req.id, crate::gates::PlanApprovalDecision::ApproveOnce)
        );
        let out = handle.await.unwrap();
        assert_eq!(out["success"], true);
        assert!(out["message"].as_str().unwrap().contains("Plan approved"));
        // Validation: empty steps never reaches the gate.
        let out2 = crate::common::SubmitPlanTool
            .execute(json!({ "title": "T", "steps": [] }), &ctx)
            .await;
        assert_eq!(out2["success"], false);
        assert_eq!(gates.plan.pending_count(), 0);
    }

    #[tokio::test]
    async fn confirmation_gate_clears_pending_on_cancel_and_timeout() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let gate = Arc::new(
            ActionConfirmationGate::new(settings, None).with_timeout(Duration::from_millis(80)),
        );

        // Timeout clears pending slot automatically (fail-closed)
        let approved = gate
            .confirm_action(
                DestructiveActionType::ShellCommand,
                "Run cmd",
                "whoami",
                vec![],
                "",
                None,
            )
            .await;
        assert!(!approved);
        assert!(gate.current_pending().is_none());

        // Dropped/cancelled future also clears pending slot via RAII ClearOnDrop
        let gate2 = gate.clone();
        let fut = tokio::spawn(async move {
            gate2
                .confirm_action(
                    DestructiveActionType::HostFileDelete,
                    "Delete",
                    "a.txt",
                    vec![],
                    "",
                    None,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(gate.current_pending().is_some());
        fut.abort();
        let _ = fut.await;
        assert!(gate.current_pending().is_none());
    }

    #[test]
    fn ssrf_blocks_private_loopback_and_metadata_urls() {
        assert!(validate_public_http_url("http://127.0.0.1:8080/a").is_err());
        assert!(validate_public_http_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_public_http_url("http://192.168.1.1").is_err());
        assert!(validate_public_http_url("http://localhost:3000").is_err());
        assert!(validate_public_http_url("file:///C:/Windows/System32").is_err());
        assert!(validate_public_http_url("https://example.com/docs").is_ok());
    }

    #[tokio::test]
    async fn scoped_fs_blocks_escapes_and_performs_crud() {
        let tmp = tempfile_dir("scoped_fs");
        let shared_dir = tmp.join("shared");
        let outside_dir = tmp.join("outside");
        std::fs::create_dir_all(&shared_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_shared_folders(&[SharedFolderConfig {
            path: shared_dir.display().to_string(),
            read_only: false,
        }]);

        let resolver = ScopedHostFileResolver::new(settings.clone());
        assert!(
            resolver
                .resolve(Some("..\\outside\\secret.txt"), false)
                .is_err()
        );
        assert!(
            resolver
                .resolve(Some(r"\\?\C:\Windows\win.ini"), false)
                .is_err()
        );
        assert!(resolver.resolve(Some("sub/new.txt"), true).is_ok());

        let ctx = test_context(settings, tmp.join("ws"));
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        let w = reg
            .invoke_by_name(
                "fs_write",
                json!({ "path": "notes.txt", "content": "alpha\nbeta" }),
            )
            .await;
        assert!(w.succeeded, "write output: {}", w.content);

        let r = reg
            .invoke_by_name("fs_read", json!({ "path": "notes.txt" }))
            .await;
        assert!(r.content.contains("1| alpha"));

        let e = reg
            .invoke_by_name(
                "fs_edit",
                json!({ "path": "notes.txt", "old": "beta", "new": "gamma" }),
            )
            .await;
        assert!(e.succeeded);

        let s = reg
            .invoke_by_name("fs_search", json!({ "query": "gamma" }))
            .await;
        assert!(s.content.contains("notes.txt:2: gamma"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn powershell_executes_encoded_utf16le_in_workspace() {
        let tmp = tempfile_dir("ps_tool");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_context(settings, tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        assert_eq!(
            encode_powershell_utf16le("Write-Output 'hi'"),
            "VwByAGkAdABlAC0ATwB1AHQAcAB1AHQAIAAnAGgAaQAnAA=="
        );

        let res = reg
            .invoke_by_name(
                "execute_shell_command",
                json!({ "command": "Write-Output 'RUST_PS_OK'" }),
            )
            .await;
        assert!(res.succeeded, "ps failed: {}", res.content);
        assert!(res.content.contains("RUST_PS_OK"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_presets_and_claude_import_work() {
        let presets = popular_mcp_servers();
        assert_eq!(presets.len(), 13);
        assert!(
            presets
                .iter()
                .any(|p| p.name == "Jina AI" && p.requires_auth)
        );

        let tmp = tempfile_dir("claude_imp");
        let claude_dir = tmp.join("Claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("claude_desktop_config.json"),
            r#"{"mcpServers":{"docs":{"url":"https://mcp.context7.com/mcp"},"local":{"command":"node","args":["srv.js"]}}}"#,
        )
        .unwrap();
        let imp = import_claude_desktop_config(Some(vec![claude_dir]));
        assert_eq!(imp.servers.len(), 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn powershell_read_capped_stream_bounds_large_input() {
        let large = vec![b'X'; 512 * 1024];
        let (capped, truncated) = read_capped_stream(std::io::Cursor::new(large), 1024).await;
        assert_eq!(capped.len(), 1024);
        assert!(truncated);

        let small = b"hello world".to_vec();
        let (kept, trunc_small) = read_capped_stream(std::io::Cursor::new(small), 1024).await;
        assert_eq!(kept, b"hello world");
        assert!(!trunc_small);
    }

    #[tokio::test]
    async fn powershell_timeout_kills_child_immediately() {
        let tmp = tempfile_dir("ps_timeout");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let recorded_pid = Arc::new(std::sync::Mutex::new(None::<u32>));
        let pid_sink = recorded_pid.clone();
        let attach: AttachToJobFn = Arc::new(move |pid| {
            *pid_sink.lock().unwrap() = Some(pid);
        });

        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: tmp.clone(),
            workspace_dir: tmp.clone(),
            conversation_id: Some("conv-timeout".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: Some(attach),
            subagent_mode: None,
            browser_profile: None,
        });
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        let res = reg
            .invoke_by_name(
                "execute_shell_command",
                json!({ "command": "Start-Sleep -Seconds 30", "timeout_seconds": 1 }),
            )
            .await;
        assert!(!res.succeeded, "timed out command must fail");
        assert!(
            res.content.contains("timed out"),
            "unexpected output: {}",
            res.content
        );

        let pid = recorded_pid
            .lock()
            .unwrap()
            .expect("attach_child_pid must receive spawned PowerShell PID");
        #[cfg(windows)]
        {
            assert!(
                !is_process_alive(pid),
                "timed-out PowerShell process {pid} must be terminated immediately"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn powershell_large_file_middle_is_searchable_after_a_real_read() {
        let tmp = tempfile_dir("ps_read");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let reg = ToolRegistry::new(
            test_context(settings, tmp.clone()),
            crate::all_builtin_tools(),
        );
        let data = format!(
            "FIRST{}MIDDLE_CHECK{}LAST",
            "A".repeat(1_100_000),
            "B".repeat(1_100_000)
        );
        std::fs::write(tmp.join("big.txt"), data).unwrap();
        let id = "ps-file-test";
        let read=reg.invoke_by_name_with_id(id,"execute_shell_command",
            json!({"command":"$ErrorActionPreference='Stop'; [Console]::Out.WriteLine((Get-Content -LiteralPath .\\big.txt -Raw)); [Console]::Out.Flush(); Start-Sleep -Milliseconds 500"}));
        tokio::pin!(read);
        let mut measured = 0;
        let out = loop {
            tokio::select! {
                v=&mut read=>break v,
                _=tokio::time::sleep(std::time::Duration::from_millis(25))=>{
                    measured=measured.max(crate::progress::amount(id).unwrap_or(0));
                }
            }
        };
        assert!(
            out.succeeded,
            "{}",
            out.content.chars().take(3000).collect::<String>()
        );
        assert!(
            measured > 1_000_000,
            "received {measured} during command. {}",
            out.content.chars().take(640).collect::<String>()
        );
        assert_eq!(crate::progress::amount(id), None);
        assert!(out.content.len() < 16000);
        let result: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(result["stdout_capture_capped"], false);
        assert!(out.content.contains("FIRST") && out.content.contains("LAST"));
        assert!(!out.content.contains("MIDDLE_CHECK"));
        for query in [
            json!({"grep":"middle_check"}),
            json!({"offset":1_099_990,"length":500}),
        ] {
            let mut args = query;
            args["id"] = result["stdout_id"].clone();
            let page = reg.invoke_by_name("read_result", args).await;
            assert!(
                page.succeeded && page.content.contains("MIDDLE_CHECK"),
                "{}",
                page.content
            );
        }
        reg.context
            .settings
            .set_tool_enabled("execute_shell_command", false);
        let denied = reg
            .invoke_by_name(
                "read_result",
                json!({"id":result["stdout_id"], "grep":"MIDDLE_CHECK"}),
            )
            .await;
        assert!(!denied.succeeded && !denied.content.contains("MIDDLE_CHECK"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn powershell_caps_oversized_stdout_safely() {
        let tmp = tempfile_dir("ps_cap");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_context(settings, tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        let res = reg
            .invoke_by_name(
                "execute_shell_command",
                json!({ "command": "Write-Output (('A' * 25000) + 'TAIL_MARKER_OK')" }),
            )
            .await;
        assert!(res.succeeded, "ps cap failed: {}", res.content);
        let parsed: Value = serde_json::from_str(&res.content).unwrap();
        let stdout = parsed["stdout"].as_str().unwrap();
        assert!(
            stdout.chars().count() <= 15_000,
            "stdout exceeded cap: {}",
            stdout.chars().count()
        );
        assert!(
            stdout.contains("TAIL_MARKER_OK"),
            "head+tail cap must preserve trailing error/summary"
        );
        assert_eq!(parsed["stdout_truncated"].as_bool(), Some(true));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn mcp_stdio_attaches_job_captures_bounded_stderr_and_kills_on_drop() {
        let recorded_pid = Arc::new(std::sync::Mutex::new(None::<u32>));
        let pid_sink = recorded_pid.clone();
        let attach: AttachToJobFn = Arc::new(move |pid| {
            *pid_sink.lock().unwrap() = Some(pid);
        });

        let script = "1..230 | ForEach-Object { [Console]::Error.WriteLine(\"mcp-err-$_\") }; Start-Sleep -Seconds 30";
        let encoded = encode_powershell_utf16le(script);
        let args = vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-EncodedCommand".to_string(),
            encoded,
        ];

        let session = StdioMcpSession::spawn_with_job(
            "powershell.exe",
            &args,
            &BTreeMap::new(),
            Some(&attach),
        )
        .await
        .expect("spawn stdio session");

        let pid = session.child_pid().expect("child pid present");
        assert_eq!(*recorded_pid.lock().unwrap(), Some(pid));

        // Wait up to 4s for stderr lines to arrive in the bounded ring buffer.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let mut logs = Vec::new();
        while tokio::time::Instant::now() < deadline {
            logs = session.stderr_snapshot();
            if logs.iter().any(|l| l.contains("mcp-err-230")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            logs.iter().any(|l| l.contains("mcp-err-230")),
            "expected final stderr line in ring, got {} lines",
            logs.len()
        );
        assert!(
            logs.len() <= MAX_STDERR_LINES,
            "stderr ring must be capped at {MAX_STDERR_LINES}, got {}",
            logs.len()
        );
        assert!(
            !logs.iter().any(|l| l == "mcp-err-1"),
            "oldest stderr line must be evicted once ring exceeds capacity"
        );

        // Drop without calling close() -> Drop must kill child cleanly.
        drop(session);
        tokio::time::sleep(Duration::from_millis(150)).await;
        #[cfg(windows)]
        {
            assert!(
                !is_process_alive(pid),
                "stdio MCP child {pid} must be killed on Drop"
            );
        }
    }

    #[tokio::test]
    async fn mcp_manager_attaches_job_and_exposes_stderr_ring() {
        let tmp = tempfile_dir("mcp_mgr");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let script = "[Console]::Error.WriteLine('MCP_BOOT_DIAGNOSTIC'); exit 1";
        let encoded = encode_powershell_utf16le(script);
        settings.set_mcp_servers(&[McpServerConfig {
            id: "srv-diag".into(),
            name: "DiagServer".into(),
            url: String::new(),
            headers: BTreeMap::new(),
            is_enabled: true,
            require_write_confirmation: true,
            transport_type: McpTransportType::Stdio,
            command: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-EncodedCommand".into(),
                encoded,
            ],
            env: BTreeMap::new(),
            cwd: String::new(),
            oauth: None,
        }]);

        let attached_pids = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
        let pids_sink = attached_pids.clone();
        let attach: AttachToJobFn = Arc::new(move |pid| {
            pids_sink.lock().unwrap().push(pid);
        });

        let manager = McpServerManager::new(settings.clone()).with_attach_child_pid(attach);
        let ctx = test_context(settings, tmp.clone());
        let reg = ToolRegistry::new(ctx, vec![]);

        manager.sync_all(&reg).await;
        assert!(
            !attached_pids.lock().unwrap().is_empty(),
            "McpServerManager must invoke AttachToJobFn for spawned stdio MCP server"
        );
        let statuses = manager.status_snapshot().await;
        assert!(
            matches!(statuses.get("srv-diag"), Some(McpServerStatus::Error(_))),
            "exiting MCP server should record Error status"
        );

        // Allow stderr reader task a moment to drain the pipe before checking diagnostics.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut diag = Vec::new();
        while tokio::time::Instant::now() < deadline {
            diag = manager.stderr_logs("srv-diag").await;
            if diag.iter().any(|l| l.contains("MCP_BOOT_DIAGNOSTIC")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(
            diag.iter().any(|l| l.contains("MCP_BOOT_DIAGNOSTIC")),
            "expected stderr diagnostics to be exposed on McpServerManager, got: {diag:?}"
        );
        let all = manager.all_stderr_logs().await;
        assert!(all.contains_key("srv-diag"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ssrf_blocks_ipv6_fqdn_and_encoded_private_hosts() {
        assert!(validate_public_http_url("http://[::1]:8080/secret").is_err());
        assert!(validate_public_http_url("http://[::ffff:127.0.0.1]/secret").is_err());
        assert!(validate_public_http_url("http://[::ffff:169.254.169.254]/meta").is_err());
        assert!(validate_public_http_url("http://localhost./admin").is_err());
        assert!(validate_public_http_url("http://api.localhost/admin").is_err());
        assert!(validate_public_http_url("http://service.internal/admin").is_err());
        assert!(validate_public_http_url("http://0x7f000001/").is_err());
        assert!(validate_public_http_url("http://2130706433/").is_err());
        assert!(validate_public_http_url("ftp://example.com/file").is_err());
    }

    #[tokio::test]
    async fn web_fetch_blocks_ssrf_redirects_and_excessive_hops() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let secret_hits = Arc::new(AtomicUsize::new(0));
        let secret_hits_srv = secret_hits.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = secret_hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let resp = match path {
                        "/redir-loopback" => format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        "/redir-metadata" => "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                        "/redir-localhost" => format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        "/redir-file" => "HTTP/1.1 302 Found\r\nLocation: file:///C:/Windows/win.ini\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                        "/loop" => "HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                        "/hop1" => "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                        "/final" => "HTTP/1.1 200 OK\r\nContent-Length: 27\r\nConnection: close\r\n\r\n<html><body>OK_FINAL</body>".to_string(),
                        "/secret" => {
                            hits.fetch_add(1, Ordering::SeqCst);
                            "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nSECRET".to_string()
                        }
                        _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        // Allow only hop 0 to connect to our local mock redirector; enforce full public SSRF
        // validation on every redirect hop (hop >= 1).
        for entry_path in [
            "/redir-loopback",
            "/redir-metadata",
            "/redir-localhost",
            "/redir-file",
        ] {
            let start_url = format!("http://127.0.0.1:{port}{entry_path}");
            let hop_idx = Arc::new(AtomicUsize::new(0));
            let res =
                fetch_with_validated_redirects(&client, &start_url, 5, false, move |hop_url| {
                    let idx = hop_idx.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if idx == 0 {
                            Ok(url::Url::parse(&hop_url).unwrap())
                        } else {
                            let (validated, _) = validate_and_resolve_public_url(&hop_url).await?;
                            Ok(validated)
                        }
                    }
                })
                .await;
            assert!(
                res.is_err(),
                "SSRF redirect from {entry_path} must be blocked, got: {res:?}"
            );
        }

        // Redirect loop exceeding 5 hops must be rejected.
        let loop_url = format!("http://127.0.0.1:{port}/loop");
        let loop_res =
            fetch_with_validated_redirects(&client, &loop_url, 5, false, |hop_url| async move {
                Ok(url::Url::parse(&hop_url).unwrap())
            })
            .await;
        assert!(
            loop_res
                .as_ref()
                .is_err_and(|e| e.contains("Too many redirects")),
            "expected max redirect error, got: {loop_res:?}"
        );

        // Valid relative redirect within hop cap succeeds.
        let ok_url = format!("http://127.0.0.1:{port}/hop1");
        let (status, body, final_url) =
            fetch_with_validated_redirects(&client, &ok_url, 5, false, |hop_url| async move {
                Ok(url::Url::parse(&hop_url).unwrap())
            })
            .await
            .expect("allowed redirect should succeed");
        assert_eq!(status, 200);
        assert!(body.contains("OK_FINAL"));
        assert_eq!(final_url.path(), "/final");

        // Direct WebFetchTool invocation against loopback must also be blocked without connecting.
        let tmp = tempfile_dir("ssrf_direct");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_context(settings, tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());
        let direct = reg
            .invoke_by_name(
                "web_fetch",
                json!({ "url": format!("http://127.0.0.1:{port}/secret") }),
            )
            .await;
        assert!(!direct.succeeded);
        assert_eq!(
            secret_hits.load(Ordering::SeqCst),
            0,
            "secret loopback endpoint must never be contacted"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn web_search_parses_ddg_lite_handles_challenges_and_is_registered() {
        let builtins = crate::common::common_tools();
        assert!(
            builtins.iter().any(|t| t.id() == "web_search"),
            "web_search must be registered in common_tools()"
        );
        assert_eq!(
            encode_url_query_component("rust lang & async"),
            "rust+lang+%26+async"
        );

        let html = r#"
        <table>
          <tr><td><a rel="nofollow" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F&amp;rut=123" class='result-link'>Rust &amp; <b>Cargo</b></a></td></tr>
          <tr><td class='result-snippet'>Fast &quot;systems&quot; language &#x27;2026&#39;&nbsp;edition.</td></tr>
          <tr><td><a rel="nofollow" href="//example.org/docs" class="result-link">Protocol Relative</a></td></tr>
          <tr><td class="result-snippet">Second snippet</td></tr>
          <tr><td><a class="result-link">Missing Href Skipped</a></td></tr>
          <tr><td><a href="https://r3.example.com" class="result-link">Three</a></td></tr>
          <tr><td class="result-snippet">S3</td></tr>
          <tr><td><a href="https://r4.example.com" class="result-link">Four</a></td></tr>
          <tr><td class="result-snippet">S4</td></tr>
          <tr><td><a href="https://r5.example.com" class="result-link">Five</a></td></tr>
          <tr><td class="result-snippet">S5</td></tr>
          <tr><td><a href="https://r6.example.com" class="result-link">Six Over Cap</a></td></tr>
          <tr><td class="result-snippet">S6</td></tr>
        </table>
        "#;

        let ok = interpret_ddg_response(200, "OK", html);
        assert_eq!(ok["success"].as_bool(), Some(true));
        let results = ok["results"].as_array().unwrap();
        assert_eq!(results.len(), 5, "must cap at 5 results");
        assert_eq!(results[0]["title"], "Rust & Cargo");
        assert_eq!(results[0]["url"], "https://www.rust-lang.org/");
        assert_eq!(
            results[0]["snippet"],
            "Fast \"systems\" language '2026' edition."
        );
        assert_eq!(results[1]["url"], "https://example.org/docs");

        let challenge_202 = interpret_ddg_response(202, "Accepted", "<html></html>");
        assert_eq!(challenge_202["success"].as_bool(), Some(false));

        let challenge_html = interpret_ddg_response(
            200,
            "OK",
            "<div class='anomaly-modal'>Bots use DuckDuckGo</div>",
        );
        assert_eq!(challenge_html["success"].as_bool(), Some(false));

        let rate_limited = interpret_ddg_response(429, "Too Many Requests", "");
        assert_eq!(rate_limited["success"].as_bool(), Some(false));

        let empty = interpret_ddg_response(200, "OK", "<html><body>No matches</body></html>");
        assert_eq!(empty["success"].as_bool(), Some(true));
        assert_eq!(empty["results"].as_array().unwrap().len(), 0);
        assert_eq!(empty["message"], "No results found");

        // Empty query fails cleanly via ToolRegistry.
        let tmp = tempfile_dir("web_search_empty");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_context(settings, tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());
        let res = reg
            .invoke_by_name("web_search", json!({ "query": "   " }))
            .await;
        assert!(!res.succeeded);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn total_privacy_mode_blocks_web_and_http_mcp_but_allows_local_and_stdio() {
        let tmp = tempfile_dir("privacy_mode");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_total_privacy_mode(true);
        let ctx = test_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        let fetch = reg
            .invoke_by_name("web_fetch", json!({ "url": "https://example.com" }))
            .await;
        assert!(!fetch.succeeded);
        assert!(fetch.content.contains("Total Privacy Mode"));

        // Compatibility alias fetch_url is also blocked under Total Privacy Mode.
        let alias_fetch = reg
            .invoke_by_name("fetch_url", json!({ "url": "https://example.com" }))
            .await;
        assert!(!alias_fetch.succeeded);
        assert!(alias_fetch.content.contains("Total Privacy Mode"));

        let search = reg
            .invoke_by_name("web_search", json!({ "query": "rust" }))
            .await;
        assert!(!search.succeeded);
        assert!(search.content.contains("Total Privacy Mode"));

        // Local tools & compatibility alias get_local_time remain allowed.
        let calc = reg
            .invoke_by_name("calculate", json!({ "expression": "6 * 7" }))
            .await;
        assert!(calc.succeeded);
        assert!(calc.content.contains("42"));

        let local_time = reg.invoke_by_name("get_local_time", json!({})).await;
        assert!(local_time.succeeded);
        assert!(local_time.content.contains("epoch_ms"));

        // HTTP MCP server is blocked; stdio MCP server still spawns.
        let encoded =
            encode_powershell_utf16le("[Console]::Error.WriteLine('STDIO_ALLOWED'); exit 1");
        settings.set_mcp_servers(&[
            McpServerConfig {
                id: "http-srv".into(),
                name: "CloudMcp".into(),
                url: "https://mcp.example.com/mcp".into(),
                headers: BTreeMap::new(),
                is_enabled: true,
                require_write_confirmation: true,
                transport_type: McpTransportType::Http,
                command: String::new(),
                args: vec![],
                env: BTreeMap::new(),
                cwd: String::new(),
                oauth: None,
            },
            McpServerConfig {
                id: "stdio-srv".into(),
                name: "LocalMcp".into(),
                url: String::new(),
                headers: BTreeMap::new(),
                is_enabled: true,
                require_write_confirmation: true,
                transport_type: McpTransportType::Stdio,
                command: "powershell.exe".into(),
                args: vec![
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-EncodedCommand".into(),
                    encoded,
                ],
                env: BTreeMap::new(),
                cwd: String::new(),
                oauth: None,
            },
        ]);

        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let mgr = McpServerManager::new(settings);
        mgr.sync_all(&reg).await;
        let statuses = mgr.status_snapshot().await;
        match statuses.get("http-srv") {
            Some(McpServerStatus::Error(msg)) => assert!(msg.contains("Total Privacy Mode")),
            other => panic!("expected HTTP MCP privacy block, got {other:?}"),
        }
        match statuses.get("stdio-srv") {
            Some(McpServerStatus::Error(msg)) => {
                assert!(
                    !msg.contains("Total Privacy Mode"),
                    "stdio MCP must not be blocked by Total Privacy Mode: {msg}"
                );
            }
            other => panic!("expected stdio MCP to attempt spawn, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    pub(crate) async fn approve_memory(
        settings: &AppSettings,
        workspace: &std::path::Path,
        name: &str,
        args: Value,
    ) -> gestu_llm::engine::ToolExecutionOutput {
        use crate::gates::{ConsentGates, MemoryConsentOutcome};
        let mut ctx = test_context(settings.clone(), workspace.to_path_buf());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        Arc::get_mut(&mut ctx).unwrap().gates = Some(gates.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());
        let soul = matches!(name, "promote_learning" | "update_soul");
        let mut notices = if soul {
            gates.soul.subscribe()
        } else {
            gates.memory.subscribe()
        };
        notices.borrow_and_update();
        let call = reg.invoke_by_name(name, args);
        tokio::pin!(call);
        tokio::select! {
            _ = &mut call => panic!("{name} bypassed approval"),
            note = notices.changed() => note.unwrap(),
        }
        if soul {
            assert!(
                gates
                    .soul
                    .respond(gates.soul.current_pending().unwrap().id, true)
            );
        } else {
            let request = gates.memory.current_pending().unwrap();
            let choice = if request.is_forget {
                MemoryConsentOutcome::Forget
            } else {
                MemoryConsentOutcome::Keep
            };
            assert!(gates.memory.respond(request.id, choice));
        }
        call.await
    }

    #[tokio::test]
    async fn desktop_p0_tools_open_url_memory_log_promote_notification_and_fs_metadata() {
        // open_url validation
        assert!(crate::common::validate_open_url("https://example.com/docs").is_ok());
        assert!(crate::common::validate_open_url("http://localhost:3000").is_ok());
        assert!(crate::common::validate_open_url("file:///C:/Windows/win.ini").is_err());
        assert!(crate::common::validate_open_url("javascript:alert(1)").is_err());
        assert!(crate::common::validate_open_url("").is_err());

        // send_notification XML escaping
        let toast_script = crate::common::build_notification_toast_script(
            "Build & <Alert>",
            "Don't break \"XML\" 'quotes'",
        );
        assert!(toast_script.contains("Build &amp; &lt;Alert&gt;"));
        assert!(toast_script.contains("Don&apos;t break &quot;XML&quot; &apos;quotes&apos;"));

        let tmp = tempfile_dir("desktop_p0_tools");
        let shared_dir = tmp.join("shared");
        std::fs::create_dir_all(&shared_dir).unwrap();
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_shared_folders(&[SharedFolderConfig {
            path: shared_dir.display().to_string(),
            read_only: false,
        }]);
        let ctx = test_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        // memory_log & memory_search
        let logged = approve_memory(
            &settings,
            &tmp,
            "memory_log",
            json!({ "content": "Finished Wave 2a backend tools", "tags": ["wave2a", "tools"] }),
        )
        .await;
        assert!(logged.succeeded, "memory_log failed: {}", logged.content);

        let searched = reg
            .invoke_by_name("memory_search", json!({ "query": "wave2a" }))
            .await;
        assert!(searched.succeeded);
        assert!(searched.content.contains("Finished Wave 2a backend tools"));

        // promote_learning -> appends memory content into Soul (requires Lite/Pro)
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let saved = approve_memory(
            &settings,
            &tmp,
            "memory_store",
            json!({ "key": "coding_style", "content": "Prefer explicit Rust error types" }),
        )
        .await;
        assert!(saved.succeeded);
        let promoted = approve_memory(
            &settings,
            &tmp,
            "promote_learning",
            json!({ "key": "coding_style", "reason": "Consistent user preference" }),
        )
        .await;
        assert!(
            promoted.succeeded,
            "promote_learning failed: {}",
            promoted.content
        );
        assert!(
            settings
                .soul_text()
                .contains("Prefer explicit Rust error types")
        );

        // send_notification rejects blank title/body
        let bad_notif = reg
            .invoke_by_name("send_notification", json!({ "title": "", "body": "hi" }))
            .await;
        assert!(!bad_notif.succeeded);

        // fs_write returns created_file metadata
        let written = reg
            .invoke_by_name(
                "fs_write",
                json!({ "path": "report.md", "content": "# Hello\nWorld" }),
            )
            .await;
        assert!(written.succeeded, "fs_write failed: {}", written.content);
        let written_json: Value = serde_json::from_str(&written.content).unwrap();
        assert_eq!(written_json["created_file"]["name"], "report.md");
        assert_eq!(
            written_json["created_file"]["size_bytes"].as_u64(),
            Some(13)
        );
        assert!(
            written_json["created_file"]["path"]
                .as_str()
                .unwrap()
                .ends_with("report.md")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn tool_result_store_spills_oversized_output_and_pages_via_read_result() {
        use crate::registry::DynamicTool;
        use crate::tool_results::ToolResultStore;

        let tmp = tempfile_dir("tool_results_spill");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_context(settings, tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        assert!(ToolResultStore::sanitize_id("../../etc/passwd").is_none());

        // Register a dynamic tool returning >16,000 chars so ToolRegistry spills it automatically.
        let mut big = String::new();
        for i in 1..=600 {
            big.push_str(&format!(
                "line-{i:04}: payload-token-{i} {}\n",
                "z".repeat(25)
            ));
        }
        let big_clone = big.clone();
        reg.set_mcp_tools(vec![Arc::new(DynamicTool {
            server: None,
            id: "mcp_demo_dump".into(),
            server_name: "Demo".into(),
            require_confirmation: false,
            read_only_hint: false,
            destructive_hint: false,
            schema: gestu_llm::stream::ToolSchema {
                name: "mcp_demo_dump".into(),
                description: "Dumps large output".into(),
                parameters: json!({ "type": "object", "properties": {} }),
            },
            runner: Arc::new(move |_| {
                let text = big_clone.clone();
                Box::pin(async move { Value::String(text) })
            }),
        })]);

        let out = reg
            .invoke_by_name_with_id("call-spill-1", "mcp_demo_dump", json!({}))
            .await;
        assert!(out.succeeded);
        let preview: Value = serde_json::from_str(&out.content).unwrap();
        let id = preview["result_id"].as_str().unwrap();
        assert_ne!(id, "call-spill-1");
        assert_eq!(preview["truncated"], true);
        assert_eq!(
            preview["next_offset"],
            preview["preview"].as_str().unwrap().chars().count()
        );
        let stored = reg.result_store().get(id).unwrap();
        assert!(stored.content.starts_with("--- BEGIN UNTRUSTED MCP_DEMO_DUMP ["));
        assert!(stored.content.contains(&big));
        assert!(reg.result_store().get(&format!("../{id}")).is_none());

        // Page with offset + length via read_result
        let page = reg
            .invoke_by_name(
                "read_result",
                json!({ "id": id, "offset": 16000, "length": 1000 }),
            )
            .await;
        assert!(page.succeeded, "read_result failed: {}", page.content);
        let chunk: Value = serde_json::from_str(&page.content).unwrap();
        assert_eq!(chunk["next_offset"], 17000);
        assert_eq!(
            chunk["content"],
            stored.content.chars().skip(16000).take(1000).collect::<String>()
        );

        // Grep via read_result
        let grepped = reg
            .invoke_by_name(
                "read_result",
                json!({ "id": id, "grep": "payload-token-599" }),
            )
            .await;
        assert!(grepped.succeeded);
        assert!(
            grepped
                .content
                .contains("600: line-0599: payload-token-599"),
            "unexpected grep output: {}",
            grepped.content
        );
        for bad in [
            json!({"id":id, "length":1, "limit":2}),
            json!({"id":id, "offset":-1}),
            json!({"id":id, "length":0}),
            json!({"id":id, "grep":42}),
        ] {
            assert!(!reg.invoke_by_name("read_result", bad).await.succeeded);
        }
        // Workspace feedback must retain a usable page envelope in the next model call.
        std::fs::create_dir_all(tmp.join(".gestu")).unwrap();
        let cfg = json!({"PostToolUse":[{"matcher":"read_result","hooks":[
            {"command":"Write-Output 'test hook'"}]}]});
        std::fs::write(tmp.join(".gestu/hooks.json"), cfg.to_string()).unwrap();
        let page = reg
            .invoke_by_name("read_result", json!({"id":id,"length":15}))
            .await;
        let page: Value = serde_json::from_str(&page.content).unwrap();
        assert_eq!(page["next_offset"], 15);
        assert!(
            page["hook_feedback"]
                .as_str()
                .unwrap()
                .contains("test hook")
        );
        let mut other = test_context(reg.context.settings.clone(), tmp.clone());
        Arc::get_mut(&mut other).unwrap().conversation_id = Some("conv-2".into());
        let other = reg.with_context_keeping_shared_folders(Arc::try_unwrap(other).ok().unwrap());
        assert!(
            !other
                .invoke_by_name("read_result", json!({"id":id}))
                .await
                .succeeded
        );
        let file = std::fs::File::options()
            .write(true)
            .open(stored.path)
            .unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60))
            .unwrap();
        drop(file);
        assert!(
            !reg.invoke_by_name("read_result", json!({"id":id}))
                .await
                .succeeded
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn find_tools_and_load_tools_discover_deferred_mcp_catalog() {
        use crate::registry::DynamicTool;
        use gestu_llm::engine::ToolExecutor;

        let tmp = tempfile_dir("find_load_tools");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_context(settings, tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        let mut dyn_tools = Vec::new();
        for i in 0..10 {
            let name = if i == 9 {
                "mcp_github_search_issues".to_string()
            } else {
                format!("mcp_srv_tool_{i}")
            };
            dyn_tools.push(Arc::new(DynamicTool {
                server: None,
                id: name.clone(),
                server_name: "GitHub".into(),
                require_confirmation: false,
                read_only_hint: false,
                destructive_hint: false,
                schema: gestu_llm::stream::ToolSchema {
                    name,
                    description: format!("Tool #{i} description"),
                    parameters: json!({ "type": "object", "properties": {} }),
                },
                runner: Arc::new(|_| Box::pin(async { json!({ "success": true }) })),
            }));
        }
        reg.set_mcp_tools(dyn_tools);

        let initial_schemas = reg.tool_schemas();
        assert!(initial_schemas.iter().any(|s| s.name == "find_tools"));
        assert!(initial_schemas.iter().any(|s| s.name == "load_tools"));
        assert!(
            !initial_schemas
                .iter()
                .any(|s| s.name == "mcp_github_search_issues")
        );

        let found = reg
            .invoke_by_name("find_tools", json!({ "query": "search_issues" }))
            .await;
        assert!(found.succeeded);
        assert!(found.content.contains("mcp_github_search_issues"));

        let loaded = reg
            .invoke_by_name(
                "load_tools",
                json!({ "names": ["mcp_github_search_issues"] }),
            )
            .await;
        assert!(loaded.succeeded);
        assert!(loaded.content.contains("\"newly_loaded\":1"));
        assert!(
            reg.tool_schemas()
                .iter()
                .any(|s| s.name == "mcp_github_search_issues")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn skills_frontmatter_discovery_install_toggle_and_tools() {
        use crate::skills::{SkillManager, SkillSource, parse_skill_frontmatter};

        let fm_inline = parse_skill_frontmatter(
            "---\r\nname: rust-audit\r\ndescription: \"Audit Rust crates\"\r\ntriggers: [audit, clippy, unsafe]\r\n---\r\nCheck all unsafe blocks.\r\n",
        )
        .expect("inline triggers parse");
        assert_eq!(fm_inline.id, "rust-audit");
        assert_eq!(fm_inline.description, "Audit Rust crates");
        assert_eq!(fm_inline.triggers, vec!["audit", "clippy", "unsafe"]);
        assert!(fm_inline.body.contains("Check all unsafe blocks."));

        let fm_list = parse_skill_frontmatter(
            "---\nname: deploy-win\ndescription: Windows release checklist\ntriggers:\n  - release\n  - installer\n---\nBuild release.\n",
        )
        .expect("block list triggers parse");
        assert_eq!(fm_list.triggers, vec!["release", "installer"]);

        // Validation rejections
        assert!(parse_skill_frontmatter("no frontmatter").is_err());
        assert!(parse_skill_frontmatter("---\nname: unclosed\ndescription: x\n").is_err());
        assert!(parse_skill_frontmatter("---\nname: BadCase\ndescription: x\n---\nbody").is_err());
        assert!(parse_skill_frontmatter("---\nname: bad--id\ndescription: x\n---\nbody").is_err());
        assert!(parse_skill_frontmatter("---\nname: ok-id\ndescription: \n---\nbody").is_err());

        let tmp = tempfile_dir("skills_mgr");
        let data_dir = tmp.join("data");
        let ws_dir = tmp.join("ws");
        std::fs::create_dir_all(ws_dir.join(".agents").join("skills").join("ws-skill")).unwrap();
        std::fs::write(
            ws_dir
                .join(".agents")
                .join("skills")
                .join("ws-skill")
                .join("SKILL.md"),
            "---\nname: ws-skill\ndescription: Workspace skill\ntriggers: [ws-trigger]\n---\nWorkspace body\n",
        )
        .unwrap();

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let mgr = SkillManager::new(settings.clone(), data_dir.clone(), Some(ws_dir.clone()));

        let installed = mgr
            .install_skill(
                "---\nname: custom-local\ndescription: Local installed skill\ntriggers: [local-op]\n---\nLocal instructions\n",
            )
            .expect("install skill");
        assert_eq!(installed.source, SkillSource::LocalData);

        let all = mgr.list_skills();
        assert!(
            all.iter()
                .any(|s| s.id == "code-review" && s.source == SkillSource::Bundled)
        );
        assert!(
            all.iter()
                .any(|s| s.id == "custom-local" && s.source == SkillSource::LocalData)
        );
        assert!(
            all.iter()
                .any(|s| s.id == "ws-skill" && s.source == SkillSource::Workspace)
        );

        assert_eq!(mgr.match_triggers("/ws-skill run now").len(), 1);
        assert_eq!(mgr.match_triggers("please run local-op").len(), 1);

        // Disable & verify tool behavior
        mgr.set_enabled("custom-local", false);
        assert!(mgr.match_triggers("/custom-local").is_empty());

        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: data_dir.clone(),
            workspace_dir: ws_dir.clone(),
            conversation_id: Some("conv-skills".into()),
            unattended: true,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        let list_out = reg.invoke_by_name("skill_list", json!({})).await;
        assert!(list_out.succeeded);
        assert!(list_out.content.contains("ws-skill"));
        assert!(!list_out.content.contains("custom-local"));

        let load_disabled = reg
            .invoke_by_name("skill_load", json!({ "id": "custom-local" }))
            .await;
        assert!(!load_disabled.succeeded);

        let load_ok = reg
            .invoke_by_name("skill_load", json!({ "id": "ws-skill" }))
            .await;
        assert!(load_ok.succeeded);
        assert!(load_ok.content.contains("Workspace body"));

        assert!(mgr.delete_skill("custom-local").unwrap());
        assert!(!mgr.delete_skill("custom-local").unwrap());
        assert!(mgr.delete_skill("../escape").is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn harness_apply_patch_sha256_tracker_todos_and_instructions() {
        use crate::harness::{
            FileObservationTracker, HarnessGoalState, HarnessTodoItem, TodoStatus,
            apply_patch_to_dir, discover_workspace_instructions, render_workspace_instructions,
        };

        let tmp = tempfile_dir("harness_patch");
        let existing_file = tmp.join("hello.txt");
        let delete_me = tmp.join("old.txt");
        std::fs::write(&existing_file, "line1\r\nline2\r\nline3\r\n").unwrap();
        std::fs::write(&delete_me, "obsolete\n").unwrap();

        let tracker = FileObservationTracker::new();

        // Read-before-edit rejects modifying unread file
        let unread_patch = "*** Begin Patch\n*** Update File: hello.txt\n@@\n line1\n-line2\n+LINE_TWO\n line3\n*** End Patch";
        let err = apply_patch_to_dir(&tmp, unread_patch, Some(&tracker)).unwrap_err();
        assert!(err.to_string().contains("must be read before editing"));

        // Observe files -> apply multi-file Add + Update (CRLF preserved) + Delete
        tracker.observe_file(&existing_file).unwrap();
        tracker.observe_file(&delete_me).unwrap();

        let multi_patch = "\
*** Begin Patch
*** Add File: sub/new.txt
+alpha
+beta
*** Update File: hello.txt
@@
 line1
-line2
+LINE_TWO
 line3
*** Delete File: old.txt
*** End Patch";
        let summary = apply_patch_to_dir(&tmp, multi_patch, Some(&tracker)).expect("apply multi");
        assert_eq!(summary.added, vec!["sub/new.txt"]);
        assert_eq!(summary.updated, vec!["hello.txt"]);
        assert_eq!(summary.deleted, vec!["old.txt"]);
        assert_eq!(
            std::fs::read_to_string(&existing_file).unwrap(),
            "line1\r\nLINE_TWO\r\nline3\r\n"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.join("sub/new.txt")).unwrap(),
            "alpha\nbeta\n"
        );
        assert!(!delete_me.exists());

        // Move to operation (tracker was auto-updated on previous write!)
        let move_patch = "\
*** Begin Patch
*** Update File: sub/new.txt
*** Move to: moved/renamed.txt
@@
 alpha
-beta
+gamma
*** End Patch";
        let move_summary = apply_patch_to_dir(&tmp, move_patch, Some(&tracker)).expect("move");
        assert_eq!(
            move_summary.moved,
            vec![("sub/new.txt".to_string(), "moved/renamed.txt".to_string())]
        );
        assert!(!tmp.join("sub/new.txt").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.join("moved/renamed.txt")).unwrap(),
            "alpha\ngamma\n"
        );

        // External disk mutation triggers stale SHA-256 guard
        std::fs::write(&existing_file, "tampered\r\n").unwrap();
        let stale_err = apply_patch_to_dir(&tmp, unread_patch, Some(&tracker)).unwrap_err();
        assert!(stale_err.to_string().contains("Stale file content"));

        // Path escape blocked
        let escape_patch = "*** Begin Patch\n*** Add File: ../escape.txt\n+bad\n*** End Patch";
        assert!(apply_patch_to_dir(&tmp, escape_patch, None).is_err());

        // Todo / Goal state helpers
        let mut goal = HarnessGoalState::new("Ship Wave 2a");
        goal.upsert_item(HarnessTodoItem {
            id: "t1".into(),
            title: "Build patch engine".into(),
            status: TodoStatus::InProgress,
            notes: None,
        });
        goal.upsert_item(HarnessTodoItem {
            id: "t2".into(),
            title: "Run tests".into(),
            status: TodoStatus::Pending,
            notes: None,
        });
        assert_eq!(goal.progress(), (0, 2));
        assert!(goal.set_status("t1", TodoStatus::Completed, Some("verified".into())));
        assert_eq!(goal.progress(), (1, 2));
        let md = goal.render_markdown();
        assert!(md.contains("(1/2)"));
        assert!(md.contains("[x] **Build patch engine**"));

        // Workspace instruction discovery (`GESTU.md`, `AGENTS.md`, `CLAUDE.md`)
        std::fs::write(tmp.join("GESTU.md"), "Follow Rust 2024 idioms.").unwrap();
        std::fs::write(tmp.join("AGENTS.md"), "Keep clippy clean.").unwrap();
        let docs = discover_workspace_instructions(&tmp);
        assert_eq!(docs.len(), 2);
        let rendered = render_workspace_instructions(&tmp).unwrap();
        assert!(rendered.contains("GESTU.md"));
        assert!(rendered.contains("AGENTS.md"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn harness_persistent_powershell_preserves_state_and_background_jobs_work() {
        use crate::harness::{BackgroundJobRegistry, PersistentPowerShellSession};

        let tmp = tempfile_dir("harness_ps");
        let sub = tmp.join("nested");
        std::fs::create_dir_all(&sub).unwrap();

        let recorded_pid = Arc::new(std::sync::Mutex::new(None::<u32>));
        let pid_sink = recorded_pid.clone();
        let attach: AttachToJobFn = Arc::new(move |pid| {
            *pid_sink.lock().unwrap() = Some(pid);
        });

        let session = PersistentPowerShellSession::start(&tmp, Some(&attach))
            .await
            .expect("start persistent ps");
        let pid = session.child_pid().expect("ps pid");
        assert_eq!(*recorded_pid.lock().unwrap(), Some(pid));

        let r1 = session
            .run(
                "$script:harness_token = 'PERSIST_42'; Set-Location 'nested'",
                Duration::from_secs(10),
            )
            .await
            .expect("cmd 1");
        assert!(r1.success, "cmd1 failed: {r1:?}");

        let r2 = session
            .run(
                "Write-Output \"$script:harness_token|$(Split-Path -Leaf (Get-Location))\"",
                Duration::from_secs(10),
            )
            .await
            .expect("cmd 2");
        assert!(r2.success, "cmd2 failed: {r2:?}");
        assert!(
            r2.stdout.contains("PERSIST_42|nested"),
            "persistent PS must keep variables and cwd across calls, got: {:?}",
            r2.stdout
        );

        let huge = session
            .run(
                "[Console]::Write('BEGIN' + ('X' * 2000000) + 'LAST')",
                Duration::from_secs(12),
            )
            .await
            .unwrap();
        assert!(
            huge.success
                && huge.truncated
                && huge.stdout.starts_with("BEGIN")
                && huge.stdout.ends_with("LAST")
        );
        assert!(huge.stdout.len() < 33000);
        let after = session
            .run("Write-Output 'READY_AGAIN'", Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(after.stdout, "READY_AGAIN");
        session.close().await;
        #[cfg(windows)]
        {
            assert!(
                !is_process_alive(pid),
                "closed persistent PowerShell process {pid} must exit"
            );
        }

        // Background PowerShell job registry: start -> output -> list -> kill
        let jobs = BackgroundJobRegistry::new();
        let quick = jobs
            .start("Write-Output 'BG_JOB_DONE'", &tmp, None)
            .expect("start quick job");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut saw_output = false;
        while tokio::time::Instant::now() < deadline {
            let out = jobs.output(&quick.id).unwrap();
            if out.stdout.iter().any(|l| l.contains("BG_JOB_DONE")) && !out.running {
                saw_output = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            saw_output,
            "quick background job must capture stdout and finish"
        );

        let sleeper = jobs
            .start("Start-Sleep -Seconds 30", &tmp, None)
            .expect("start sleeper job");
        assert_eq!(jobs.list().len(), 2);
        assert!(jobs.kill(&sleeper.id).unwrap());
        tokio::time::sleep(Duration::from_millis(120)).await;
        if let Some(sleep_pid) = sleeper.pid {
            #[cfg(windows)]
            assert!(
                !is_process_alive(sleep_pid),
                "killed background job {sleep_pid} must terminate"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn email_tools_setup_privacy_block_protocol_helpers_and_mock_servers() {
        use crate::email::{
            format_smtp_message, imap_quote, parse_email_headers, parse_imap_search_uids,
            validate_email_address,
        };
        use crate::gates::ConsentGates;

        // Protocol & injection safety helpers
        assert!(validate_email_address("alice@example.com").is_ok());
        assert!(validate_email_address("alice@example.com\r\nBcc: evil@x.com").is_err());
        assert!(validate_email_address("not-an-email").is_err());
        assert_eq!(imap_quote(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(imap_quote("bad\r\nline").is_err());

        let mime = format_smtp_message(
            "alice@example.com",
            &["bob@example.com".into()],
            &[],
            "Hello",
            "Line 1\n.DotLine\nEnd",
        )
        .unwrap();
        assert!(mime.contains("Subject: Hello\r\n"));
        assert!(mime.contains("\r\n..DotLine\r\n"));
        assert!(mime.ends_with("\r\n.\r\n"));
        assert!(
            format_smtp_message(
                "alice@example.com",
                &["bob@example.com".into()],
                &[],
                "Bad\r\nInjected: 1",
                "body"
            )
            .is_err()
        );

        assert_eq!(
            parse_imap_search_uids(&["* SEARCH 10 20 35".into()]),
            vec![10, 20, 35]
        );
        let (subj, from, to, date) = parse_email_headers(
            "Subject: Weekly Update\r\nFrom: a@b.com\r\nTo: c@d.com\r\nDate: Mon, 1 Jan 2026\r\n",
        );
        assert_eq!(subj, "Weekly Update");
        assert_eq!(from, "a@b.com");
        assert_eq!(to, "c@d.com");
        assert_eq!(date, "Mon, 1 Jan 2026");

        let tmp = tempfile_dir("email_tools");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(ctx, crate::all_builtin_tools());

        // Total Privacy Mode hard-blocks all email tools
        settings.set_total_privacy_mode(true);
        for (tool_name, args) in [
            (
                "setup_email",
                json!({ "email": "u@gmail.com", "password": "pw" }),
            ),
            ("list_email_accounts", json!({})),
            ("list_email_folders", json!({})),
            ("list_emails", json!({})),
            ("read_email", json!({ "uid": 1 })),
            ("search_emails", json!({ "query": "invoice" })),
            (
                "send_email",
                json!({ "to": "b@example.com", "subject": "hi", "body": "ok" }),
            ),
            ("delete_email", json!({ "uid": 1 })),
        ] {
            let out = reg.invoke_by_name(tool_name, args).await;
            assert!(
                !out.succeeded,
                "{tool_name} must fail in Total Privacy Mode"
            );
            assert!(
                out.content.contains("Total Privacy Mode"),
                "{tool_name} error must cite Total Privacy Mode: {}",
                out.content
            );
        }

        // Disable Total Privacy Mode -> setup_email auto-detects Gmail & redacts password
        settings.set_total_privacy_mode(false);
        let setup_gmail = reg
            .invoke_by_name(
                "setup_email",
                json!({ "email": "user@gmail.com", "password": "app-password-secret" }),
            )
            .await;
        assert!(
            setup_gmail.succeeded,
            "setup_email failed: {}",
            setup_gmail.content
        );
        assert!(setup_gmail.content.contains("imap.gmail.com"));
        assert!(!setup_gmail.content.contains("app-password-secret"));

        let listed_accts = reg.invoke_by_name("list_email_accounts", json!({})).await;
        assert!(listed_accts.succeeded);
        assert!(!listed_accts.content.contains("app-password-secret"));

        // Mock plain-TCP IMAP + SMTP servers on loopback to verify end-to-end protocol & confirmation gate
        let imap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let imap_port = imap_listener.local_addr().unwrap().port();
        let commands = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let observed = commands.clone();
        let scenario = Arc::new(std::sync::Mutex::new("normal"));
        let state = scenario.clone();
        let live = settings.clone();
        let imap_task = tokio::spawn(async move {
            loop {
                let state = state.clone();
                let live = live.clone();
                let observed = observed.clone();
                let Ok((mut sock, _)) = imap_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = sock.write_all(b"* OK Mock IMAP Ready\r\n").await;
                    let mut buf = [0u8; 2048];
                    loop {
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
                        for line in chunk.lines() {
                            let mut parts = line.splitn(2, ' ');
                            let tag = parts.next().unwrap_or("A0");
                            let rest = parts.next().unwrap_or("").trim();
                            if !rest.starts_with("LOGIN ") {
                                observed.lock().unwrap().push(rest.to_owned());
                            }
                            let case = *state.lock().unwrap();
                            let data = match rest {
                                "CAPABILITY" if case == "uidplus" => {
                                    "* CAPABILITY IMAP4rev1 UIDPLUS\r\n"
                                }
                                "CAPABILITY" => "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n",
                                "LIST \"\" \"*\"" => match case {
                                    "many folders" => {
                                        let rows = (0..52)
                                            .map(|n| format!("* LIST () \"/\" Box{n:02}\r\n"))
                                            .collect::<String>();
                                        let _ = sock
                                            .write_all(
                                                format!("{rows}{tag} OK done\r\n").as_bytes(),
                                            )
                                            .await;
                                        continue;
                                    }
                                    "hidden trash" => {
                                        "* LIST (\\Trash \\NoSelect) \"/\" Bin\r\n* LIST () \"/\" \"Deleted Items\"\r\n"
                                    }
                                    "list private" => {
                                        live.set_total_privacy_mode(true);
                                        "* LIST () \"/\" Secret\r\n"
                                    }
                                    "parent disabled" => {
                                        live.set_tool_enabled("list_emails", false);
                                        "* LIST () \"/\" Secret\r\n"
                                    }
                                    "list revoked" => {
                                        live.set_tool_enabled("list_email_folders", false);
                                        "* LIST () \"/\" Secret\r\n"
                                    }
                                    "malformed" => "* LIST () \"/\" \"broken\r\n",
                                    "quoted" => {
                                        "* LIST (\\Noselect) \"/\" Root\r\n* LIST () \"/\" \"Box \\\"X\\\"\"\r\n"
                                    }
                                    "missing" => "* LIST () \"/\" Archive\r\n",
                                    "noselect" => "* LIST (\\Trash \\NoSelect) \"/\" Bin\r\n",
                                    "ambiguous" => {
                                        "* LIST (\\Trash) \"/\" A\r\n* LIST (\\Trash) \"/\" B\r\n"
                                    }
                                    "aliases" => "* LIST () \"/\" Trash\r\n* LIST () \"/\" Bin\r\n",
                                    "renamed" => "* LIST (\\Trash) \"/\" Other\r\n",
                                    "conventional" => "* LIST () \"/\" \"Deleted Items\"\r\n",
                                    _ => {
                                        "* LIST () \"/\" Trash\r\n* LIST (\\HasNoChildren \\Trash) \"/\" \"[Mail]/Bin\"\r\n"
                                    }
                                },
                                "EXAMINE \"[Mail]/Bin\"" if case == "replaced bin" => {
                                    "* OK [UIDVALIDITY 91] changed\r\n"
                                }
                                "EXAMINE \"[Mail]/Bin\""
                                | "EXAMINE \"Other\""
                                | "EXAMINE \"Deleted Items\"" => "* OK [UIDVALIDITY 90] trash\r\n",
                                "EXAMINE \"Receipts\""
                                | "SELECT \"Receipts\""
                                | "EXAMINE \"INBOX\"" => match case {
                                    "no validity" => "* 1 EXISTS\r\n",
                                    "replaced source" => "* OK [UIDVALIDITY 22] changed\r\n",
                                    _ => "* OK [UIDVALIDITY 21] source\r\n",
                                },
                                "UID SEARCH UID 42" if case == "gone" => "* SEARCH\r\n",
                                _ if rest.starts_with("UID SEARCH") => {
                                    if case == "late disable" {
                                        live.set_tool_enabled("delete_email", false);
                                    }
                                    "* SEARCH 42\r\n"
                                }
                                _ if rest.starts_with("UID MOVE ") && case == "move refused" => {
                                    let _ = sock
                                        .write_all(format!("{tag} NO denied\r\n").as_bytes())
                                        .await;
                                    continue;
                                }
                                _ if rest.starts_with("UID MOVE ") && case == "no-op" => "",
                                _ if rest.starts_with("UID MOVE ") => "* 1 EXPUNGE\r\n",
                                _ => "",
                            };
                            if !data.is_empty() {
                                let _ = sock
                                    .write_all(format!("{data}{tag} OK done\r\n").as_bytes())
                                    .await;
                            } else if rest.contains("HEADER.FIELDS") {
                                let hdr = "Subject: Mock Mail\r\nFrom: sender@example.com\r\nTo: me@local.test\r\nDate: Tue, 2 Jan 2026\r\n";
                                let resp = format!(
                                    "* 1 FETCH (UID 42 BODY[HEADER.FIELDS (SUBJECT FROM TO DATE)] {{{}}}\r\n{hdr})\r\n{tag} OK FETCH done\r\n",
                                    hdr.len()
                                );
                                let _ = sock.write_all(resp.as_bytes()).await;
                            } else if rest.contains("BODY.PEEK[TEXT]") {
                                let body = "Hello from mock IMAP!";
                                let resp = format!(
                                    "* 1 FETCH (UID 42 BODY[TEXT] {{{}}}\r\n{body})\r\n{tag} OK FETCH done\r\n",
                                    body.len()
                                );
                                let _ = sock.write_all(resp.as_bytes()).await;
                            } else if rest.starts_with("LOGOUT") {
                                let _ = sock
                                    .write_all(format!("* BYE\r\n{tag} OK LOGOUT\r\n").as_bytes())
                                    .await;
                                return;
                            } else {
                                let _ = sock.write_all(format!("{tag} OK\r\n").as_bytes()).await;
                            }
                        }
                    }
                });
            }
        });

        let smtp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let smtp_port = smtp_listener.local_addr().unwrap().port();
        let smtp_received = Arc::new(std::sync::Mutex::new(String::new()));
        let smtp_sink = smtp_received.clone();
        let smtp_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = smtp_listener.accept().await {
                let _ = sock.write_all(b"220 mock.smtp ESMTP\r\n").await;
                let mut buf = [0u8; 4096];
                let mut in_data = false;
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    smtp_sink.lock().unwrap().push_str(&text);
                    if in_data {
                        if text.contains("\r\n.\r\n") {
                            in_data = false;
                            let _ = sock.write_all(b"250 Queued\r\n").await;
                        }
                        continue;
                    }
                    let upper = text.trim().to_ascii_uppercase();
                    if upper.starts_with("EHLO")
                        || upper.starts_with("MAIL FROM")
                        || upper.starts_with("RCPT TO")
                    {
                        let _ = sock.write_all(b"250 OK\r\n").await;
                    } else if upper.starts_with("AUTH LOGIN") {
                        let _ = sock.write_all(b"334 VXNlcm5hbWU6\r\n").await;
                    } else if upper.starts_with("DATA") {
                        in_data = true;
                        let _ = sock.write_all(b"354 Go ahead\r\n").await;
                    } else if upper.starts_with("QUIT") {
                        let _ = sock.write_all(b"221 Bye\r\n").await;
                        break;
                    } else if smtp_sink.lock().unwrap().matches("334").count() == 0
                        && !upper.is_empty()
                    {
                        // Username -> 334 Password, Password -> 235 Auth OK
                        let sent_so_far = smtp_sink.lock().unwrap().lines().count();
                        if sent_so_far <= 3 {
                            let _ = sock.write_all(b"334 UGFzc3dvcmQ6\r\n").await;
                        } else {
                            let _ = sock.write_all(b"235 Auth OK\r\n").await;
                        }
                    }
                }
            }
        });

        let setup_local = reg
            .invoke_by_name(
                "setup_email",
                json!({
                    "email": "me@local.test",
                    "password": "pw",
                    "imap_host": "127.0.0.1",
                    "imap_port": imap_port,
                    "imap_use_tls": false,
                    "smtp_host": "127.0.0.1",
                    "smtp_port": smtp_port,
                    "smtp_use_starttls": false,
                    "is_default": true
                }),
            )
            .await;
        assert!(
            setup_local.succeeded,
            "setup local failed: {}",
            setup_local.content
        );

        for invalid in [
            json!({"account_id":"not-configured"}),
            json!({"account_id":"me@local.test","account":"other"}),
            json!({"offset":-1}),
            json!({"limit":0}),
            json!({"limit":"5"}),
            json!({"folder":"Trash"}),
        ] {
            assert!(
                !reg.invoke_by_name("list_email_folders", invalid)
                    .await
                    .succeeded
            );
        }
        assert!(commands.lock().unwrap().is_empty());
        for (case, args, expected) in [
            (
                "normal",
                json!({"account_id":"me@local.test"}),
                json!([
                  {"name":"Trash","is_trash":false},{"name":"[Mail]/Bin","is_trash":true}
                ]),
            ),
            (
                "conventional",
                json!({"account":"me@local.test"}),
                json!([{"name":"Deleted Items","is_trash":true}]),
            ),
            (
                "ambiguous",
                json!({}),
                json!([{"name":"A","is_trash":false},{"name":"B","is_trash":false}]),
            ),
            (
                "hidden trash",
                json!({}),
                json!([{"name":"Deleted Items","is_trash":false}]),
            ),
            (
                "quoted",
                json!({}),
                json!([{"name":"Box \"X\"","is_trash":false}]),
            ),
            (
                "many folders",
                json!({"offset":50,"limit":2}),
                json!([{"name":"Box50","is_trash":false},{"name":"Box51","is_trash":false}]),
            ),
        ] {
            *scenario.lock().unwrap() = case;
            let response = reg.invoke_by_name("list_email_folders", args).await;
            assert!(response.succeeded, "{case}: {}", response.content);
            let payload: Value = serde_json::from_str(&response.content).unwrap();
            assert_eq!(payload["account"], "me@local.test");
            assert_eq!(payload["folders"], expected);
            assert!(payload["next_offset"].is_null());
        }
        let first = reg
            .invoke_by_name("list_email_folders", json!({"limit":200}))
            .await;
        let page: Value = serde_json::from_str(&first.content).unwrap();
        assert_eq!(page["folders"].as_array().unwrap().len(), 50);
        assert_eq!(page["next_offset"], 50);
        for case in [
            "malformed",
            "list revoked",
            "list private",
            "parent disabled",
        ] {
            *scenario.lock().unwrap() = case;
            let response = reg.invoke_by_name("list_email_folders", json!({})).await;
            assert!(!response.succeeded && !response.content.contains("Secret"));
            settings.set_tool_enabled("list_email_folders", true);
            settings.set_tool_enabled("list_emails", true);
            settings.set_total_privacy_mode(false);
        }
        *scenario.lock().unwrap() = "normal";
        assert!(
            commands
                .lock()
                .unwrap()
                .iter()
                .all(|c| matches!(c.as_str(), r#"LIST "" "*""# | "LOGOUT"))
        );
        commands.lock().unwrap().clear();

        let listed = reg.invoke_by_name("list_emails", json!({})).await;
        assert!(listed.succeeded, "list_emails failed: {}", listed.content);
        assert!(listed.content.contains("Mock Mail"));

        let read_res = reg.invoke_by_name("read_email", json!({ "uid": 42 })).await;
        assert!(
            read_res.succeeded,
            "read_email failed: {}",
            read_res.content
        );
        assert!(read_res.content.contains("Hello from mock IMAP!"));

        let search_res = reg
            .invoke_by_name("search_emails", json!({ "query": "Mock" }))
            .await;
        assert!(
            search_res.succeeded,
            "search_emails failed: {}",
            search_res.content
        );
        assert!(search_res.content.contains("Mock Mail"));
        let scoped = reg
            .invoke_by_name(
                "search_emails",
                json!({
                    "account_id":"me@local.test","folder":"Receipts","from":"sender@example.com",
                    "subject":"May \"rent\"","since":"2-Jan-2026"
                }),
            )
            .await;
        assert!(scoped.succeeded, "{}", scoped.content);
        let observed = commands.lock().unwrap().clone();
        assert!(observed.contains(&r#"SELECT "Receipts""#.to_string()));
        assert!(
            observed.contains(
                &r#"UID SEARCH FROM "sender@example.com" SUBJECT "May \"rent\"" SINCE 02-Jan-2026"#
                    .to_string()
            )
        );
        for args in [
            json!({"query":"rent","account_id":"nonexistent"}),
            json!({"query":"rent","account_id":"me@local.test","account":"other"}),
            json!({"query":"rent","folder":"Receipts","mailbox":"INBOX"}),
            json!({"query":"rent","since":"31-Feb-2026"}),
            json!({"query":"rent","from":"fake\r\nbogus"}),
            json!({"query":"rent","subject":false}),
        ] {
            let rejected = reg.invoke_by_name("search_emails", args).await;
            assert!(!rejected.succeeded);
            assert!(!rejected.content.contains("app-password-secret"));
        }

        for (tool, args) in [
            ("read_email", json!({"uid":42,"mark_read":true})),
            (
                "send_email",
                json!({"to":"dest@example.com","subject":"x","body":"x","draft":true}),
            ),
            ("delete_email", json!({"uid":42,"permanent":false})),
            ("list_emails", json!({"unread_only":1})),
            ("search_emails", json!({"query":"x","limit":-1})),
        ] {
            assert!(!reg.invoke_by_name(tool, args).await.succeeded);
        }
        let unconfirmed = reg.invoke_by_name("delete_email", json!({"uid":42})).await;
        assert!(!unconfirmed.succeeded, "{}", unconfirmed.content);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&unconfirmed.content).unwrap()["policy_denied"],
            true
        );
        assert_eq!(*commands.lock().unwrap(), observed);
        commands.lock().unwrap().clear();

        let send_res = reg
            .invoke_by_name(
                "send_email",
                json!({
                    "to": "dest@example.com",
                    "subject": "Test SMTP",
                    "body": "Body line\n.dot"
                }),
            )
            .await;
        assert!(
            send_res.succeeded,
            "send_email failed: {}",
            send_res.content
        );
        assert!(smtp_received.lock().unwrap().contains("..dot"));

        // Verify confirmation gate blocks send_email & delete_email when declined/timed out
        let mut gates = ConsentGates::new(settings.clone(), None);
        gates.action = Arc::new(
            ActionConfirmationGate::new(settings.clone(), None)
                .with_timeout(Duration::from_millis(60)),
        );
        let gated_ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: tmp.clone(),
            workspace_dir: tmp.clone(),
            conversation_id: Some("conv-email-gate".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: Some(Arc::new(gates)),
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });
        let gated_reg = ToolRegistry::new(gated_ctx.clone(), crate::all_builtin_tools());
        for (name, args) in [
            (
                "send_email",
                json!({"to":"dest@example.com","cc":"other@example.com","subject":"Check","body":"x"}),
            ),
            ("delete_email", json!({"uid":42})),
        ] {
            let gate = &gated_ctx.gates.as_ref().unwrap().action;
            let mut notices = gate.subscribe();
            notices.borrow_and_update();
            let call = gated_reg.invoke_by_name(name, args);
            tokio::pin!(call);
            tokio::select! {
                _ = &mut call => panic!("mail operation bypassed consent"),
                note=notices.changed()=>note.unwrap(),
            }
            let pending = gate.current_pending().unwrap();
            gated_ctx.settings.set_total_privacy_mode(true);
            assert!(gate.respond(pending.id, true));
            let result = call.await;
            assert!(!result.succeeded && result.content.contains("access changed"));
            gated_ctx.settings.set_total_privacy_mode(false);
        }

        // No mutation may occur unless the approved UID and both mailboxes still match.
        let target = json!({"account_id":"me@local.test","uid":42,"folder":"Receipts"});
        let gate = &gated_ctx.gates.as_ref().unwrap().action;
        let mut notices = gate.subscribe();
        for case in [
            "uidplus",
            "missing",
            "noselect",
            "hidden trash",
            "ambiguous",
            "aliases",
            "no validity",
            "gone",
            "already trash",
            "padded source",
            "permanent",
        ] {
            *scenario.lock().unwrap() = case;
            let mut args = target.clone();
            if case == "already trash" {
                args["folder"] = json!("[Mail]/Bin");
            }
            if case == "padded source" {
                args["folder"] = json!(" Receipts");
            }
            if case == "permanent" {
                args["permanent"] = json!(true);
            }
            notices.borrow_and_update();
            tokio::select! {
                result = gated_reg.invoke_by_name("delete_email", args) => assert!(!result.succeeded, "{case}"),
                _ = notices.changed() => panic!("unsafe target reached consent: {case}"),
            }
        }
        let settings = &gated_ctx.settings;
        let store = gestu_storage::EmailAccountStore::new(settings.clone());
        let original = store.default_account().unwrap();
        for case in [
            "normal",
            "decline",
            "disable",
            "account",
            "late disable",
            "replaced source",
            "replaced bin",
            "renamed",
            "gone",
            "uidplus",
            "move refused",
            "no-op",
            "conventional",
        ] {
            let dest = if case == "conventional" {
                "Deleted Items"
            } else {
                "[Mail]/Bin"
            };
            *scenario.lock().unwrap() = if case == "conventional" {
                case
            } else {
                "normal"
            };
            notices.borrow_and_update();
            let call = gated_reg.invoke_by_name("delete_email", target.clone());
            tokio::pin!(call);
            tokio::select! {
                result = &mut call => panic!("{case} bypassed approval: {}", result.content),
                note = notices.changed() => note.unwrap(),
            }
            let pending = gate.current_pending().unwrap();
            assert_eq!(pending.action_type, DestructiveActionType::EmailDelete);
            assert_eq!(pending.destination, dest);
            for visible in ["me@local.test", "Receipts", "UID 42", dest] {
                assert!(pending.target_name.contains(visible), "{visible}");
            }
            for field in ["me@local.test", "Receipts", "42", "21", "90", dest] {
                assert!(
                    pending.details.iter().any(|(_, value)| value == field),
                    "{field}"
                );
            }
            *scenario.lock().unwrap() = case;
            match case {
                "disable" => settings.set_tool_enabled("delete_email", false),
                "account" => assert!(store.remove("me@local.test")),
                _ => {}
            }
            if case == "normal" {
                assert!(gate.respond_allow_session(pending.id));
            } else {
                assert!(gate.respond(pending.id, case != "decline"));
            }
            let result = call.await;
            let success = matches!(case, "normal" | "conventional");
            assert_eq!(result.succeeded, success, "{case}: {}", result.content);
            if success {
                let payload: Value = serde_json::from_str(&result.content).unwrap();
                assert_eq!(payload["destination_folder"], dest);
                assert_eq!(payload["moved_uid"], 42);
            }
            let wire = std::mem::take(&mut *commands.lock().unwrap());
            let writes: Vec<_> = wire
                .iter()
                .filter(|cmd| {
                    !matches!(
                        cmd.split_whitespace().next(),
                        Some("EXAMINE" | "SELECT" | "LIST" | "CAPABILITY" | "LOGOUT")
                    ) && !cmd.starts_with("UID SEARCH ")
                })
                .cloned()
                .collect();
            if success || matches!(case, "move refused" | "no-op") {
                assert_eq!(writes, [format!("UID MOVE 42 \"{dest}\"")]);
            } else {
                assert!(writes.is_empty(), "{case}: {writes:?}");
            }
            settings.set_tool_enabled("delete_email", true);
            store.upsert(original.clone());
        }
        *scenario.lock().unwrap() = "normal";

        let declined_send = gated_reg
            .invoke_by_name(
                "send_email",
                json!({ "to": "dest@example.com", "subject": "Blocked", "body": "no" }),
            )
            .await;
        assert!(!declined_send.succeeded);
        assert!(declined_send.content.contains("declined"));

        let declined_del = gated_reg
            .invoke_by_name("delete_email", json!({ "uid": 42 }))
            .await;
        assert!(!declined_del.succeeded);
        assert!(declined_del.content.contains("declined"));

        imap_task.abort();
        smtp_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn centralized_tool_policy_distinguishes_attended_and_unattended_runs() {
        use crate::gates::ConsentGates;
        use crate::registry::{DynamicTool, ToolEffect, ToolPolicy};
        use gestu_llm::engine::ToolExecutor;

        let tmp = tempfile_dir("tool_policy");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));

        // Attended mode defers to interactive gates (policy allows upfront)
        assert!(
            ToolPolicy::evaluate_builtin("desktop_click", ToolEffect::World, &settings, false)
                .is_allowed()
        );
        assert!(
            ToolPolicy::evaluate_builtin(
                "execute_shell_command",
                ToolEffect::World,
                &settings,
                false
            )
            .is_allowed()
        );
        assert!(
            ToolPolicy::evaluate_builtin("send_email", ToolEffect::World, &settings, false)
                .is_allowed()
        );

        // Unattended mode with live 120s ConsentGates must fail fast (0ms) instead of blocking!
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        let unattended_ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: tmp.clone(),
            workspace_dir: tmp.clone(),
            conversation_id: Some("sched-policy".into()),
            unattended: true,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings.clone())),
            gates: Some(gates.clone()),
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });
        let reg = ToolRegistry::new(unattended_ctx, crate::all_builtin_tools());

        // Attach one read-only MCP tool and one write/confirmation-gated MCP tool
        reg.set_mcp_tools(vec![
            Arc::new(DynamicTool {
                server: None,
                id: "mcp_demo_read".into(),
                server_name: "Demo".into(),
                require_confirmation: false,
                read_only_hint: false,
                destructive_hint: false,
                schema: gestu_llm::stream::ToolSchema {
                    name: "mcp_demo_read".into(),
                    description: "Read-only MCP tool".into(),
                    parameters: json!({ "type": "object", "properties": {} }),
                },
                runner: Arc::new(|_| Box::pin(async { json!({ "success": true, "ok": 1 }) })),
            }),
            Arc::new(DynamicTool {
                server: None,
                id: "mcp_demo_write".into(),
                server_name: "Demo".into(),
                require_confirmation: true,
                read_only_hint: false,
                destructive_hint: false,
                schema: gestu_llm::stream::ToolSchema {
                    name: "mcp_demo_write".into(),
                    description: "Side-effecting MCP tool".into(),
                    parameters: json!({ "type": "object", "properties": {} }),
                },
                runner: Arc::new(|_| {
                    Box::pin(async { json!({ "success": true, "mutated": true }) })
                }),
            }),
        ]);

        // Unattended schemas hide blocked tools while keeping safe ones
        let schemas = reg.tool_schemas();
        assert!(schemas.iter().any(|s| s.name == "calculate"));
        assert!(schemas.iter().any(|s| s.name == "send_notification"));
        assert!(schemas.iter().any(|s| s.name == "mcp_demo_read"));
        assert!(!schemas.iter().any(|s| s.name == "desktop_click"));
        assert!(!schemas.iter().any(|s| s.name == "execute_shell_command"));
        assert!(!schemas.iter().any(|s| s.name == "send_email"));
        assert!(!schemas.iter().any(|s| s.name == "mcp_demo_write"));

        let start = std::time::Instant::now();
        for (tool, args) in [
            ("desktop_click", json!({ "x": 10, "y": 10 })),
            (
                "execute_shell_command",
                json!({ "command": "Write-Output hi" }),
            ),
            ("fs_delete", json!({ "path": "x.txt" })),
            (
                "send_email",
                json!({ "to": "a@b.com", "subject": "hi", "body": "x" }),
            ),
            ("memory_forget", json!({ "key": "k" })),
            ("mcp_demo_write", json!({})),
        ] {
            let out = reg.invoke_by_name(tool, args).await;
            assert!(!out.succeeded, "{tool} must be denied in unattended mode");
            assert!(
                out.content.contains("unattended ToolPolicy"),
                "{tool} error must cite unattended ToolPolicy: {}",
                out.content
            );
            assert!(
                gates.action.current_pending().is_none(),
                "{tool} must fail before touching interactive ActionConfirmationGate"
            );
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "all unattended policy denials must fail fast, not wait 120s"
        );

        // Safe tools & read-only MCP still succeed unattended
        let calc = reg
            .invoke_by_name("calculate", json!({ "expression": "7 * 6" }))
            .await;
        assert!(calc.succeeded);
        let mcp_read = reg.invoke_by_name("mcp_demo_read", json!({})).await;
        assert!(mcp_read.succeeded);

        // A shell grant does not enable other unattended writes.
        settings.set_root_access_enabled(true);
        settings.set_unattended_root_allowed(true);
        assert!(
            ToolPolicy::evaluate_builtin(
                "execute_shell_command",
                ToolEffect::World,
                &settings,
                true
            )
            .is_allowed()
        );
        assert!(
            !ToolPolicy::evaluate_builtin("desktop_click", ToolEffect::World, &settings, true)
                .is_allowed()
        );
        assert!(
            !ToolPolicy::evaluate_builtin("send_email", ToolEffect::World, &settings, true)
                .is_allowed()
        );

        assert!(
            !ToolPolicy::evaluate_builtin("fs_delete", ToolEffect::World, &settings, true)
                .is_allowed()
        );

        // Disabling unattended_root_allowed blocks shell again
        settings.set_unattended_root_allowed(false);
        assert!(
            !ToolPolicy::evaluate_builtin(
                "execute_shell_command",
                ToolEffect::World,
                &settings,
                true
            )
            .is_allowed()
        );

        // Full access mode unlocks desktop GUI, email send, and confirmation-gated MCP writes
        settings.set_full_access_mode(true);
        assert!(
            !ToolPolicy::evaluate_builtin("send_email", ToolEffect::World, &settings, true)
                .is_allowed()
        );
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        assert!(
            ToolPolicy::evaluate_builtin("desktop_click", ToolEffect::World, &settings, true)
                .is_allowed()
        );
        assert!(
            ToolPolicy::evaluate_builtin("send_email", ToolEffect::World, &settings, true)
                .is_allowed()
        );
        let mcp_write_ok = reg.invoke_by_name("mcp_demo_write", json!({})).await;
        assert!(mcp_write_ok.succeeded);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn builtin_tools_order_desktop_and_device_before_shell_git_lsp_subagent() {
        let ids: Vec<&'static str> = crate::all_builtin_tools()
            .into_iter()
            .map(|t| t.id())
            .collect();
        let pos = |name: &str| {
            ids.iter()
                .position(|&id| id == name)
                .unwrap_or_else(|| panic!("expected builtin tool '{name}' to be registered"))
        };
        let last_desktop = crate::desktop_control::desktop_control_tools()
            .into_iter()
            .map(|t| pos(t.id()))
            .max()
            .expect("desktop_control_tools non-empty");
        let last_device = crate::windows_device::windows_device_tools()
            .into_iter()
            .map(|t| pos(t.id()))
            .max()
            .expect("windows_device_tools non-empty");
        let first_shell = crate::powershell::powershell_tools()
            .into_iter()
            .map(|t| pos(t.id()))
            .min()
            .expect("powershell_tools non-empty");
        let first_git = crate::git_tools::git_tools()
            .into_iter()
            .map(|t| pos(t.id()))
            .min()
            .expect("git_tools non-empty");
        let first_lsp = crate::lsp::lsp_tools()
            .into_iter()
            .map(|t| pos(t.id()))
            .min()
            .expect("lsp_tools non-empty");
        let first_subagent = crate::subagent::subagent_tools()
            .into_iter()
            .map(|t| pos(t.id()))
            .min()
            .expect("subagent_tools non-empty");

        for (later_name, later_pos) in [
            ("powershell_tools", first_shell),
            ("git_tools", first_git),
            ("lsp_tools", first_lsp),
            ("subagent_tools", first_subagent),
        ] {
            assert!(
                last_desktop < later_pos,
                "desktop_control_tools (max idx {last_desktop}) must precede {later_name} (min idx {later_pos})"
            );
            assert!(
                last_device < later_pos,
                "windows_device_tools (max idx {last_device}) must precede {later_name} (min idx {later_pos})"
            );
        }
    }

    fn tempfile_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
