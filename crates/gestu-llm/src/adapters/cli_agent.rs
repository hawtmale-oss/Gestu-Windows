//! Local CLI agent adapter: runs a user-configured command line (e.g.
//! `claude -p {prompt}` or `codex exec ...`) as a subprocess per turn and
//! streams its stdout back as assistant text. The CLI agent does its own
//! tool work internally; Gestu tools are not passed through. The full
//! transcript is either substituted into the command at `{prompt}` or
//! written to the child's stdin when the template has no placeholder.

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

use super::StreamRequest;
use crate::stream::{LlmError, StreamEvent, StreamingChatResponse, TokenUsage};

/// Maximum stderr tail retained for failure messages.
const STDERR_TAIL_CHARS: usize = 4096;

/// Splits a command template into argv, honoring single/double quotes.
/// Backslash escapes the next character inside double quotes, and escapes
/// quotes/whitespace outside them (Windows paths keep literal backslashes).
pub fn split_command_template(template: &str) -> Result<Vec<String>, String> {
    let mut argv: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = template.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                match chars.peek() {
                    Some('"') | Some('\\') => {
                        cur.push(chars.next().unwrap());
                    }
                    _ => cur.push(c),
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            '\\' => match chars.peek() {
                Some(&next)
                    if next == '"' || next == '\'' || next == '\\' || next.is_whitespace() =>
                {
                    cur.push(chars.next().unwrap());
                    has_token = true;
                }
                _ => {
                    cur.push(c);
                    has_token = true;
                }
            },
            c if c.is_whitespace() => {
                if has_token || !cur.is_empty() {
                    argv.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            _ => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if in_single || in_double {
        return Err("Unterminated quote in CLI agent command.".to_string());
    }
    if has_token || !cur.is_empty() {
        argv.push(cur);
    }
    if argv.is_empty() {
        return Err("CLI agent command is empty.".to_string());
    }
    Ok(argv)
}

/// Renders the Gestu transcript the CLI agent sees on stdin / `{prompt}`.
pub fn build_transcript(req: &StreamRequest<'_>) -> String {
    let mut out = String::new();
    if let Some(system) = req.system_prompt {
        if !system.trim().is_empty() {
            out.push_str("System:\n");
            out.push_str(system.trim());
            out.push_str("\n\n");
        }
    }
    for msg in req.messages {
        let text = msg.text();
        if text.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("{:?}:\n{}\n\n", msg.role, text.trim()));
    }
    out.push_str("Assistant:\n");
    out
}

/// Builds a platform-safe `tokio::process::Command` for a CLI agent binary, resolving npm
/// `.cmd`/`.bat` shims (e.g. `claude.cmd`, `codex.cmd`, `gemini.cmd`) cleanly on Windows without
/// flashing a console window.
fn build_cli_command(program: &str, args: &[String]) -> Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let resolved = crate::subscription_auth::resolve_cli_binary(program);
        let is_batch = resolved
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
            || program.to_ascii_lowercase().ends_with(".cmd")
            || program.to_ascii_lowercase().ends_with(".bat");

        let mut cmd = if is_batch {
            let batch_path = resolved
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| program.to_string());
            let mut c = Command::new("cmd.exe");
            c.arg("/D").arg("/C").arg(batch_path).args(args);
            c
        } else {
            let bin = resolved
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| program.to_string());
            let mut c = Command::new(bin);
            c.args(args);
            c
        };
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd
    }
}

pub async fn stream_cli_agent<F>(
    req: StreamRequest<'_>,
    cancel_rx: Option<&watch::Receiver<bool>>,
    mut on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    if cancel_rx.is_some_and(|c| *c.borrow()) {
        return Err(LlmError::Cancelled);
    }
    let template = req.credentials.base_url.trim();
    tracing::info!(template_len = template.len(), "cli_agent turn start");
    if template.is_empty() {
        return Err(LlmError::Generic(
            "Local CLI agent needs a command. Set it in Settings → Services (Base URL field)."
                .to_string(),
        ));
    }
    let mut argv = split_command_template(template).map_err(LlmError::Generic)?;
    let transcript = build_transcript(&req);
    let substituted = argv.iter().any(|a| a.contains("{prompt}"));
    if substituted {
        for a in &mut argv {
            *a = a.replace("{prompt}", &transcript);
        }
    }
    let (program, args) = argv.split_first().expect("non-empty argv");
    let mut cmd = build_cli_command(program, args);
    cmd.stdin(if substituted {
        Stdio::null()
    } else {
        Stdio::piped()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| {
        tracing::warn!(program = %program, error = %e, "cli_agent spawn failed");
        LlmError::Connection(format!("Couldn't start the CLI agent ({program}): {e}"))
    })?;

    if !substituted {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(transcript.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
    }

    let stderr_tail: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(mut s) = tail.lock() {
                    s.push_str(&line);
                    s.push('\n');
                    if s.chars().count() > STDERR_TAIL_CHARS {
                        let cut = s.len() - STDERR_TAIL_CHARS;
                        s.drain(..cut);
                    }
                }
            }
        });
    }

    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let mut text = String::new();
    loop {
        let cancelled = async {
            if let Some(rx) = &cancel_rx {
                loop {
                    if *rx.borrow() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            } else {
                std::future::pending::<()>().await
            }
        };
        tokio::select! {
            _ = cancelled => {
                let _ = child.kill().await;
                return Err(LlmError::Cancelled);
            }
            line = stdout.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        text.push_str(&line);
                        text.push('\n');
                        on_event(StreamEvent::Text(format!("{line}\n")));
                    }
                    Ok(None) => break,
                    Err(e) => return Err(LlmError::Connection(format!("CLI agent output failed: {e}"))),
                }
            }
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| LlmError::Connection(format!("CLI agent failed: {e}")))?;
    if !status.success() {
        let tail = stderr_tail
            .lock()
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        return Err(LlmError::Generic(format!(
            "CLI agent exited with {status}{}",
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
        )));
    }

    Ok(StreamingChatResponse {
        text: text.trim_end().to_string(),
        reasoning: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        streamed: true,
        responses_id: None,
        updated_quota: None,
        timings: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ApiProtocol, ServiceDef};
    use crate::stream::ServiceCredentials;
    use gestu_storage::models::{ChatMessage, ChatRole};

    fn fake_service() -> ServiceDef {
        crate::catalog::service_by_id("cli-agent")
    }

    fn creds(template: &str) -> ServiceCredentials {
        ServiceCredentials {
            api_key: String::new(),
            model_id: "cli".to_string(),
            base_url: template.to_string(),
            thinking_effort: String::new(),
            is_managed_route: false,
            is_free_managed_route: false,
        }
    }

    fn msg(role: ChatRole, text: &str) -> ChatMessage {
        ChatMessage {
            id: String::new(),
            role,
            parts: vec![gestu_storage::models::MessagePart::Text(text.to_string())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        }
    }

    #[test]
    fn tokenizer_quotes_and_assignments() {
        assert_eq!(
            split_command_template("claude -p {prompt}").unwrap(),
            vec!["claude", "-p", "{prompt}"]
        );
        assert_eq!(
            split_command_template(r#""C:\Program Files\agent.exe" --flag "two words""#).unwrap(),
            vec![r"C:\Program Files\agent.exe", "--flag", "two words"]
        );
        assert_eq!(
            split_command_template("codex exec 'hello world'").unwrap(),
            vec!["codex", "exec", "hello world"]
        );
        assert!(split_command_template("").is_err());
        assert!(split_command_template("\"unterminated").is_err());
    }

    #[test]
    fn transcript_includes_system_and_roles() {
        let svc = fake_service();
        assert_eq!(svc.protocol, ApiProtocol::CliAgent);
        let c = creds("x");
        let msgs = vec![
            msg(ChatRole::User, "hello agent"),
            msg(ChatRole::Assistant, "hi there"),
        ];
        let req = StreamRequest {
            service: &svc,
            credentials: &c,
            messages: &msgs,
            system_prompt: Some("Be helpful."),
            tools: &[],
            previous_response_id: None,
            request_timeout: None,
        };
        let t = build_transcript(&req);
        assert!(t.contains("System:\nBe helpful."));
        assert!(t.contains("User:\nhello agent"));
        assert!(t.contains("Assistant:\nhi there"));
        assert!(t.ends_with("Assistant:\n"));
    }

    #[cfg(windows)]
    fn pwsh_program() -> Option<String> {
        // Prefer PowerShell 7 at its standard install location; fall back to
        // Windows PowerShell 5.1 by name (System32\WindowsPowerShell is on
        // PATH) so these spawn tests genuinely run instead of skipping.
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let path = format!(r"{pf}\PowerShell\7\pwsh.exe");
        if std::path::Path::new(&path).exists() {
            Some(format!("\"{path}\""))
        } else {
            Some("powershell".to_string())
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn spawns_pwsh_echo_and_streams_stdout() {
        let Some(pwsh) = pwsh_program() else { return };
        let svc = fake_service();
        let c = creds(&format!(
            r#"{pwsh} -NoProfile -Command "Write-Output hello-cli""#
        ));
        let msgs = vec![msg(ChatRole::User, "say hi")];
        let req = StreamRequest {
            service: &svc,
            credentials: &c,
            messages: &msgs,
            system_prompt: None,
            tools: &[],
            previous_response_id: None,
            request_timeout: None,
        };
        let mut seen = String::new();
        let resp = stream_cli_agent(req, None, |ev| {
            if let StreamEvent::Text(t) = ev {
                seen.push_str(&t);
            }
        })
        .await
        .expect("cli agent run succeeds");
        assert!(resp.text.contains("hello-cli"), "text={:?}", resp.text);
        assert!(seen.contains("hello-cli"));
        assert!(resp.tool_calls.is_empty());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn prompt_placeholder_substitutes_transcript() {
        let Some(pwsh) = pwsh_program() else { return };
        let svc = fake_service();
        let c = creds(&format!(
            r#"{pwsh} -NoProfile -Command "Write-Output '{{prompt}}'""#
        ));
        let msgs = vec![msg(ChatRole::User, "marker-xyz-123")];
        let req = StreamRequest {
            service: &svc,
            credentials: &c,
            messages: &msgs,
            system_prompt: None,
            tools: &[],
            previous_response_id: None,
            request_timeout: None,
        };
        let resp = stream_cli_agent(req, None, |_| {})
            .await
            .expect("substituted run succeeds");
        assert!(resp.text.contains("marker-xyz-123"), "text={:?}", resp.text);
    }
}
