//! gestu-cli — agent/operator CLI for a running Gestu Desktop.
//!
//! Talks to the app's loopback debug bridge (bearer token at
//! `<data_dir>/debug.port`, written by `DesktopDebugServer`).
//! Std-only HTTP over TcpStream; no async runtime in the CLI.
//!
//! Commands:
//!   status | projects | tasks <project_id> | needs-you
//!   dispatch <project_id> <prompt...> [--title T] [--preset P]
//!   approve <gate> <id> yes|no | goto <route>
//! Global `--json` anywhere switches output to the server JSON.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

const USAGE: &str = "\
Usage: gestu-cli [--json] <command> [args]

Standalone Headless Coding Agent (no GUI required):
  exec <prompt...> | -p <prompt...>        Run an autonomous agent turn in CWD (reads piped stdin too)
      [--cwd DIR] [--preset safe|standard|full_access]
      [--shell-sandbox auto|workspace-write|read-only|off]
      [--resume <session_id|last>] [--thinking off|low|medium|high|max]
      [--endpoint URL] [--api-key KEY] [--model ID]
      [--output-format text|json|stream-json] [--dry-run] [--timeout SECS]
  sessions                                 List saved standalone CLI sessions for --resume

Desktop Remote Control (requires running Gestu Desktop with --debug-server):
  status                                   Is Gestu running? Which route is showing?
  projects                                 List projects (id, name)
  tasks <project_id>                       List a project's jobs
  needs-you                                Approvals + reviews waiting on the user
  dispatch <project_id> <prompt...>        Start a job
      [--title T] [--preset safe|standard|full_access]
  approve <gate> <id> yes|no               Answer a pending approval
                                           (gates: action root memory plan soul)
  goto <route>                             Switch the app's screen
                                           (chat today studio harness projects ledger settings)
  browser navigate <url>                   Open the built-in browser at a URL
  bot hook-url                             Print this desktop's bot ingress URL";

/// Locate `<data_dir>/debug.port` the same way the app resolves its
/// data dir: `$GESTU_HOME`, else `%LOCALAPPDATA%\Gestu Data`.
fn port_file_in(
    gestu_home: Option<&str>,
    local_appdata: Option<&str>,
    user_profile: Option<&str>,
) -> Option<PathBuf> {
    if let Some(home) = gestu_home.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(home).join("debug.port"));
    }
    if let Some(local) = local_appdata.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(local).join("Gestu Data").join("debug.port"));
    }
    user_profile.filter(|s| !s.is_empty()).map(|p| {
        PathBuf::from(p)
            .join("AppData")
            .join("Local")
            .join("Gestu Data")
            .join("debug.port")
    })
}

fn debug_port_file() -> Option<PathBuf> {
    port_file_in(
        std::env::var("GESTU_HOME").ok().as_deref(),
        std::env::var("LOCALAPPDATA").ok().as_deref(),
        std::env::var("USERPROFILE").ok().as_deref(),
    )
}

fn read_port_file(path: &std::path::Path) -> Result<(u16, String), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|_| "Gestu isn't running. Start Gestu Desktop first.".to_string())?;
    let mut port = None;
    let mut token = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("PORT=") {
            port = v.trim().parse::<u16>().ok();
        } else if let Some(v) = line.strip_prefix("TOKEN=") {
            token = Some(v.trim().to_string());
        }
    }
    match (port, token) {
        (Some(p), Some(t)) if !t.is_empty() => Ok((p, t)),
        _ => Err("Gestu isn't running. Start Gestu Desktop first.".into()),
    }
}

struct Response {
    status: u16,
    body: String,
}

fn http_request(
    port: u16,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<Response, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .map_err(|_| "Gestu isn't running. Start Gestu Desktop first.".to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n"
    );
    if let Some(b) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("Couldn't reach Gestu: {e}"))?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 1024 * 1024 {
                    break;
                }
            }
            Err(e) => return Err(format!("Couldn't reach Gestu: {e}")),
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    Ok(Response { status, body })
}

fn server_error(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.get("error")
        .and_then(|e| e.as_str())
        .map(|s| s.to_string())
}

#[derive(Debug, PartialEq)]
enum Command {
    Exec {
        prompt: String,
        cwd: Option<PathBuf>,
        preset: String,
        shell_sandbox: Option<String>,
        resume: Option<String>,
        endpoint: Option<String>,
        api_key: Option<String>,
        model: Option<String>,
        thinking: Option<String>,
        output_format: String,
        dry_run: bool,
        timeout_secs: u64,
    },
    Sessions,
    Status,
    Projects,
    Tasks(String),
    NeedsYou,
    Dispatch {
        project_id: String,
        title: Option<String>,
        prompt: String,
        preset: Option<String>,
    },
    Approve {
        gate: String,
        id: u64,
        approved: bool,
    },
    Goto(String),
    BrowserNavigate(String),
    BotHookUrl,
}

fn parse_args(args: &[String]) -> Result<(bool, Command), String> {
    let json_flag = args.iter().any(|a| a == "--json");
    let rest: Vec<&String> = args.iter().filter(|a| a.as_str() != "--json").collect();
    let Some(cmd) = rest.first().map(|s| s.as_str()) else {
        return Err(USAGE.to_string());
    };
    let cmd = match cmd {
        "exec" | "-p" | "--print" => {
            let mut cwd: Option<PathBuf> = None;
            let mut preset = "safe".to_string();
            let mut shell_sandbox: Option<String> = None;
            let mut resume: Option<String> = None;
            let mut endpoint: Option<String> = None;
            let mut api_key: Option<String> = None;
            let mut model: Option<String> = None;
            let mut thinking: Option<String> = None;
            let mut output_format = if json_flag {
                "json".to_string()
            } else {
                "text".to_string()
            };
            let mut dry_run = false;
            let mut timeout_secs = 300u64;
            let mut prompt_parts: Vec<String> = Vec::new();
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--cwd" | "-C" => {
                        if let Some(v) = rest.get(i + 1) {
                            cwd = Some(PathBuf::from(v));
                        }
                        i += 2;
                    }
                    "--preset" | "--sandbox" => {
                        if let Some(v) = rest.get(i + 1) {
                            preset = v.to_ascii_lowercase();
                        }
                        i += 2;
                    }
                    "--shell-sandbox" => {
                        shell_sandbox = rest.get(i + 1).map(|s| s.to_ascii_lowercase());
                        i += 2;
                    }
                    "--resume" | "-r" => {
                        resume = rest.get(i + 1).map(|s| s.to_string());
                        i += 2;
                    }
                    "--endpoint" | "--base-url" => {
                        endpoint = rest.get(i + 1).map(|s| s.to_string());
                        i += 2;
                    }
                    "--api-key" => {
                        api_key = rest.get(i + 1).map(|s| s.to_string());
                        i += 2;
                    }
                    "--model" | "-m" => {
                        model = rest.get(i + 1).map(|s| s.to_string());
                        i += 2;
                    }
                    "--thinking" | "--effort" => {
                        thinking = rest.get(i + 1).map(|s| s.to_ascii_lowercase());
                        i += 2;
                    }
                    "--output-format" => {
                        if let Some(v) = rest.get(i + 1) {
                            output_format = v.to_ascii_lowercase();
                        }
                        i += 2;
                    }
                    "--timeout" => {
                        if let Some(v) = rest.get(i + 1).and_then(|s| s.parse::<u64>().ok()) {
                            timeout_secs = v.clamp(10, 3600);
                        }
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    other => {
                        prompt_parts.push(other.to_string());
                        i += 1;
                    }
                }
            }
            if !matches!(output_format.as_str(), "text" | "json" | "stream-json") {
                return Err(usage_line(
                    "--output-format must be text, json, or stream-json",
                ));
            }
            Command::Exec {
                prompt: prompt_parts.join(" "),
                cwd,
                preset,
                shell_sandbox,
                resume,
                endpoint,
                api_key,
                model,
                thinking,
                output_format,
                dry_run,
                timeout_secs,
            }
        }
        "sessions" => Command::Sessions,
        "status" => Command::Status,
        "projects" => Command::Projects,
        "needs-you" => Command::NeedsYou,
        "tasks" => {
            let id = rest
                .get(1)
                .ok_or_else(|| usage_line("tasks needs a project_id"))?;
            Command::Tasks(id.to_string())
        }
        "goto" => {
            let route = rest
                .get(1)
                .ok_or_else(|| usage_line("goto needs a route name"))?;
            Command::Goto(route.to_string())
        }
        "browser" => match rest.get(1).map(|s| s.as_str()) {
            Some("navigate") => {
                let url_parts: Vec<String> = rest.iter().skip(2).map(|s| s.to_string()).collect();
                if url_parts.is_empty() {
                    return Err(usage_line("browser navigate needs a URL"));
                }
                Command::BrowserNavigate(url_parts.join(" "))
            }
            _ => return Err(usage_line("browser needs a subcommand: navigate")),
        },
        "bot" => match rest.get(1).map(|s| s.as_str()) {
            Some("hook-url") => Command::BotHookUrl,
            _ => return Err(usage_line("bot needs a subcommand: hook-url")),
        },
        "dispatch" => {
            let project_id = rest
                .get(1)
                .ok_or_else(|| usage_line("dispatch needs a project_id"))?
                .to_string();
            let mut title = None;
            let mut preset = None;
            let mut prompt_parts: Vec<String> = Vec::new();
            let mut i = 2;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--title" => {
                        title = rest.get(i + 1).map(|s| s.to_string());
                        i += 2;
                    }
                    "--preset" => {
                        preset = rest.get(i + 1).map(|s| s.to_string());
                        i += 2;
                    }
                    other => {
                        prompt_parts.push(other.to_string());
                        i += 1;
                    }
                }
            }
            if prompt_parts.is_empty() {
                return Err(usage_line("dispatch needs a prompt"));
            }
            Command::Dispatch {
                project_id,
                title,
                prompt: prompt_parts.join(" "),
                preset,
            }
        }
        "approve" => {
            let gate = rest
                .get(1)
                .ok_or_else(|| usage_line("approve needs a gate"))?
                .to_string();
            let id: u64 = rest
                .get(2)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| usage_line("approve needs a numeric id"))?;
            let approved = match rest.get(3).map(|s| s.as_str()) {
                Some("yes") => true,
                Some("no") => false,
                _ => return Err(usage_line("approve needs yes or no")),
            };
            Command::Approve { gate, id, approved }
        }
        other => return Err(format!("Unknown command '{other}'.\n\n{USAGE}")),
    };
    Ok((json_flag, cmd))
}

fn usage_line(msg: &str) -> String {
    format!("{msg}.\n\n{USAGE}")
}

fn dispatch_body(
    project_id: &str,
    title: &Option<String>,
    prompt: &str,
    preset: &Option<String>,
) -> String {
    let mut v = json!({ "project_id": project_id, "prompt": prompt });
    if let Some(t) = title {
        v["title"] = json!(t);
    }
    if let Some(p) = preset {
        v["preset"] = json!(p);
    }
    v.to_string()
}

fn approve_body(gate: &str, id: u64, approved: bool) -> String {
    json!({ "gate": gate, "id": id, "approve": approved }).to_string()
}

fn json_pretty(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| body.to_string()),
        Err(_) => body.to_string(),
    }
}

fn print_json_pretty(body: &str) {
    println!("{}", json_pretty(body));
}

fn fmt_projects(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let Some(arr) = v.get("projects").and_then(|p| p.as_array()) else {
        return "No projects.".into();
    };
    if arr.is_empty() {
        return "No projects yet. Open Gestu → Projects → New project to add one.".into();
    }
    let mut out = String::from("ID  NAME\n");
    for p in arr {
        let id = p.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("");
        out.push_str(&format!("{id}  {name}\n"));
    }
    out.trim_end().to_string()
}

fn fmt_tasks(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let Some(arr) = v.get("tasks").and_then(|p| p.as_array()) else {
        return "No jobs.".into();
    };
    if arr.is_empty() {
        return "No jobs in this project yet.".into();
    }
    let mut out = String::from("STATUS  TITLE  ID\n");
    for t in arr {
        let status = t.get("status").and_then(|x| x.as_str()).unwrap_or("");
        let title = t.get("title").and_then(|x| x.as_str()).unwrap_or("");
        let id = t.get("id").and_then(|x| x.as_str()).unwrap_or("");
        out.push_str(&format!("{status}  {title}  {id}\n"));
    }
    out.trim_end().to_string()
}

fn fmt_needs_you(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let approvals = v.get("approvals").and_then(|x| x.as_u64()).unwrap_or(0);
    let reviews = v
        .get("awaiting_review")
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    if approvals == 0 && reviews == 0 {
        return "Nothing needs you. All clear.".into();
    }
    let mut out = format!("{approvals} waiting for your answer, {reviews} ready to review.\n");
    if let Some(pending) = v.get("pending").and_then(|p| p.as_array()) {
        for e in pending {
            let gate = e.get("gate").and_then(|x| x.as_str()).unwrap_or("");
            let id = e.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            let summary = e.get("summary").and_then(|x| x.as_str()).unwrap_or("");
            out.push_str(&format!("[{gate} #{id}] {summary}\n"));
        }
    }
    out.trim_end().to_string()
}

fn fmt_bot_hook_url(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let url = v.get("hook_url").and_then(|x| x.as_str()).unwrap_or("");
    if url.is_empty() {
        return "No bot hook URL available.".into();
    }
    format!(
        "{url}\nReplace <BOT_SHARED_SECRET> with the secret set on the relay Worker (wrangler secret put BOT_SHARED_SECRET)."
    )
}

fn approve_outcome_text(approved: bool, resolved: bool) -> &'static str {
    if !resolved {
        "That request is no longer waiting."
    } else if approved {
        "Request approved."
    } else {
        "Request denied."
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (json_flag, cmd) = match parse_args(&args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if matches!(cmd, Command::Sessions) {
        std::process::exit(run_list_cli_sessions(json_flag));
    }
    if let Command::Exec {
        prompt,
        cwd,
        preset,
        shell_sandbox,
        resume,
        endpoint,
        api_key,
        model,
        thinking,
        output_format,
        dry_run,
        timeout_secs,
    } = cmd
    {
        let code = run_standalone_exec(
            prompt,
            cwd,
            preset,
            shell_sandbox,
            resume,
            endpoint,
            api_key,
            model,
            thinking,
            output_format,
            dry_run,
            timeout_secs,
        );
        std::process::exit(code);
    }
    let Some(port_file) = debug_port_file() else {
        eprintln!("Gestu isn't running. Start Gestu Desktop first.");
        std::process::exit(1);
    };
    let (port, token) = match read_port_file(&port_file) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let result: Result<Response, String> = match &cmd {
        Command::Status => http_request(port, &token, "GET", "/health", None),
        Command::Projects => http_request(port, &token, "GET", "/projects", None),
        Command::Tasks(pid) => http_request(
            port,
            &token,
            "GET",
            &format!("/tasks?project_id={pid}"),
            None,
        ),
        Command::NeedsYou => http_request(port, &token, "GET", "/needs-you", None),
        Command::Dispatch {
            project_id,
            title,
            prompt,
            preset,
        } => http_request(
            port,
            &token,
            "POST",
            "/dispatch",
            Some(&dispatch_body(project_id, title, prompt, preset)),
        ),
        Command::Approve { gate, id, approved } => http_request(
            port,
            &token,
            "POST",
            "/approve",
            Some(&approve_body(gate, *id, *approved)),
        ),
        Command::Goto(route) => http_request(
            port,
            &token,
            "POST",
            "/navigate",
            Some(&json!({ "route": route }).to_string()),
        ),
        Command::BrowserNavigate(url) => http_request(
            port,
            &token,
            "POST",
            "/browser/navigate",
            Some(&json!({ "url": url }).to_string()),
        ),
        Command::BotHookUrl => http_request(port, &token, "GET", "/bot/hook-url", None),
        Command::Exec { .. } | Command::Sessions => unreachable!(),
    };
    let resp = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if resp.status >= 400 {
        eprintln!(
            "{}",
            server_error(&resp.body)
                .unwrap_or_else(|| format!("Gestu returned HTTP {}", resp.status))
        );
        std::process::exit(1);
    }
    if json_flag {
        print_json_pretty(&resp.body);
        return;
    }
    match &cmd {
        Command::Status => {
            let v: Value = serde_json::from_str(&resp.body).unwrap_or(Value::Null);
            let route = v.get("activeRoute").and_then(|x| x.as_str()).unwrap_or("?");
            let uptime = v.get("uptimeMs").and_then(|x| x.as_u64()).unwrap_or(0);
            println!("Gestu is running ({}s). Showing: {}", uptime / 1000, route);
        }
        Command::Projects => println!("{}", fmt_projects(&resp.body)),
        Command::Tasks(_) => println!("{}", fmt_tasks(&resp.body)),
        Command::NeedsYou => println!("{}", fmt_needs_you(&resp.body)),
        Command::Dispatch { .. } => {
            let v: Value = serde_json::from_str(&resp.body).unwrap_or(Value::Null);
            let id = v.get("task_id").and_then(|x| x.as_str()).unwrap_or("");
            println!("Job started: {id}");
        }
        Command::Approve { approved, .. } => {
            let v: Value = serde_json::from_str(&resp.body).unwrap_or(Value::Null);
            let resolved = v.get("resolved").and_then(|x| x.as_bool()).unwrap_or(false);
            println!("{}", approve_outcome_text(*approved, resolved));
        }
        Command::Goto(_) => {
            let v: Value = serde_json::from_str(&resp.body).unwrap_or(Value::Null);
            let route = v.get("activeRoute").and_then(|x| x.as_str()).unwrap_or("?");
            println!("Showing: {route}");
        }
        Command::BrowserNavigate(_) => {
            let v: Value = serde_json::from_str(&resp.body).unwrap_or(Value::Null);
            let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("");
            println!("Navigating: {url}");
        }
        Command::BotHookUrl => println!("{}", fmt_bot_hook_url(&resp.body)),
        Command::Exec { .. } | Command::Sessions => unreachable!(),
    }
}

#[cfg(windows)]
fn stdin_has_immediate_input(prompt_provided: bool) -> bool {
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_TYPE_CHAR: u32 = 0x0002;
    const FILE_TYPE_PIPE: u32 = 0x0003;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(nStdHandle: u32) -> isize;
        fn GetFileType(hFile: isize) -> u32;
        fn PeekNamedPipe(
            hNamedPipe: isize,
            lpBuffer: *mut u8,
            nBufferSize: u32,
            lpBytesRead: *mut u32,
            lpTotalBytesAvail: *mut u32,
            lpBytesLeftThisMessage: *mut u32,
        ) -> i32;
    }

    // SAFETY: Standard Win32 read-only queries against our own STD_INPUT_HANDLE.
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        if handle == 0 || handle == -1 {
            return false;
        }
        match GetFileType(handle) {
            FILE_TYPE_CHAR => false,
            FILE_TYPE_DISK => true,
            FILE_TYPE_PIPE => {
                if !prompt_provided {
                    return true;
                }
                // Wait briefly for piped input (e.g., `echo hi | gestu-cli -p "summarize"`),
                // without hanging forever when a CI runner or background job attaches an idle
                // open stdin pipe.
                for _ in 0..8 {
                    let mut avail: u32 = 0;
                    let ok = PeekNamedPipe(
                        handle,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null_mut(),
                        &mut avail,
                        std::ptr::null_mut(),
                    );
                    if ok == 0 {
                        // Pipe closed (EOF) with nothing unread.
                        return false;
                    }
                    if avail > 0 {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                false
            }
            _ => !prompt_provided,
        }
    }
}

#[cfg(not(windows))]
fn stdin_has_immediate_input(prompt_provided: bool) -> bool {
    !prompt_provided
}

fn read_piped_stdin(prompt_provided: bool) -> Option<String> {
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    if !stdin_has_immediate_input(prompt_provided) {
        return None;
    }
    let mut buf = String::new();
    let _ = stdin.lock().read_to_string(&mut buf);
    let trimmed = buf.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(local) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(local);
    }
    path
}

fn parse_safety_preset(raw: &str) -> gestu_storage::models::SafetyPreset {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standard" | "edit" | "workspace" => gestu_storage::models::SafetyPreset::Standard,
        "full" | "full_access" | "full-access" | "danger" => {
            gestu_storage::models::SafetyPreset::FullAccess
        }
        _ => gestu_storage::models::SafetyPreset::Safe,
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedCliSession {
    session_id: String,
    workspace: String,
    model: String,
    preset: String,
    updated_at_ms: i64,
    history: Vec<gestu_storage::models::ChatMessage>,
}

fn cli_sessions_dir(data_dir: &std::path::Path) -> PathBuf {
    let dir = data_dir.join("cli_sessions");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn default_cli_data_dir() -> PathBuf {
    if let Ok(home) = std::env::var("GESTU_HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home);
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        let p = PathBuf::from(local).join("Gestu Data");
        if std::fs::create_dir_all(&p).is_ok() {
            return p;
        }
    }
    let fallback = std::env::temp_dir().join("gestu-cli-standalone");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

fn save_cli_session(data_dir: &std::path::Path, session: &PersistedCliSession) {
    let path = cli_sessions_dir(data_dir).join(format!("{}.json", session.session_id));
    if let Ok(bytes) = serde_json::to_vec_pretty(session) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        } else {
            let _ = std::fs::write(&path, &bytes);
        }
    }
}

fn list_cli_sessions(data_dir: &std::path::Path) -> Vec<PersistedCliSession> {
    let mut out = Vec::new();
    let dir = cli_sessions_dir(data_dir);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json")
                && let Ok(raw) = std::fs::read_to_string(&p)
                && let Ok(sess) = serde_json::from_str::<PersistedCliSession>(&raw)
            {
                out.push(sess);
            }
        }
    }
    out.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    out
}

fn load_cli_session(
    data_dir: &std::path::Path,
    selector: &str,
) -> Result<PersistedCliSession, String> {
    let trimmed = selector.trim();
    if trimmed.eq_ignore_ascii_case("last") || trimmed.eq_ignore_ascii_case("latest") {
        return list_cli_sessions(data_dir)
            .into_iter()
            .next()
            .ok_or_else(|| "No saved CLI sessions found to resume.".to_string());
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let path = cli_sessions_dir(data_dir).join(format!("{clean}.json"));
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        format!("Session '{trimmed}' not found. Run `gestu-cli sessions` to list saved sessions.")
    })?;
    serde_json::from_str(&raw).map_err(|e| format!("Corrupt session '{trimmed}': {e}"))
}

fn run_list_cli_sessions(json_flag: bool) -> i32 {
    let data_dir = default_cli_data_dir();
    let sessions = list_cli_sessions(&data_dir);
    if json_flag {
        let arr: Vec<Value> = sessions
            .iter()
            .take(25)
            .map(|s| {
                json!({
                    "session_id": s.session_id,
                    "workspace": s.workspace,
                    "model": s.model,
                    "preset": s.preset,
                    "messages": s.history.len(),
                    "updated_at_ms": s.updated_at_ms,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": true, "sessions": arr }))
                .unwrap_or_default()
        );
        return 0;
    }
    if sessions.is_empty() {
        println!("No saved CLI sessions yet. Run `gestu-cli -p \"...\"` first.");
        return 0;
    }
    println!("SESSION_ID          MSGS  MODEL                     WORKSPACE");
    for s in sessions.iter().take(20) {
        println!(
            "{:<19} {:<5} {:<25} {}",
            s.session_id,
            s.history.len(),
            s.model.chars().take(24).collect::<String>(),
            s.workspace
        );
    }
    0
}

struct CliSubagentRunner {
    engine: gestu_llm::engine::ChatTurnEngine,
    base_registry: std::sync::Arc<gestu_tools::registry::ToolRegistry>,
    candidate: gestu_llm::engine::ProviderCandidate,
    data_dir: PathBuf,
    timeout_secs: u64,
}

impl gestu_tools::subagent::SubagentRunner for CliSubagentRunner {
    fn run(
        &self,
        req: gestu_tools::subagent::SubagentRequest,
    ) -> gestu_tools::subagent::SubagentFuture {
        let engine = self.engine.clone();
        let base_reg = self.base_registry.clone();
        let mut candidate = self.candidate.clone();
        if let Some(m) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && !candidate.credentials.is_managed_route
            && !candidate.credentials.is_free_managed_route
            && !matches!(m.to_ascii_lowercase().as_str(), "fast" | "cheap" | "balanced" | "strong")
        {
            candidate.credentials.model_id = m.to_string();
        }
        if let Some(eff) = req.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            candidate.credentials.thinking_effort = eff.to_string();
        }
        let data_dir = self.data_dir.clone();
        let timeout_secs = self.timeout_secs;

        Box::pin(async move {
            use gestu_llm::engine::{TurnOptions, TurnParams};
            use gestu_llm::prompt::{
                ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant,
                build_chat_system_prompt,
            };
            use gestu_storage::models::{ChatMessage, ChatRole, MessagePart, SafetyPreset};
            use gestu_tools::dispatch::{DispatchScope, ScopedExecutor};
            use gestu_tools::registry::ToolContext;

            let is_worktree = req.mode == "worktree";
            let mut created_branch = req.existing_branch.clone();
            let mut resolved_repo_root: Option<PathBuf> = None;
            let run_root = if is_worktree && !req.reuse_workspace {
                let ws_probe = req.workspace_dir.clone();
                let top = tokio::task::spawn_blocking(move || {
                    gestu_tools::git::top_level(&ws_probe)
                        .map_err(|e| format!("Worktree subagent requires a git repository: {e}"))
                })
                .await
                .map_err(|e| format!("Failed resolving git repository: {e}"))??;
                let short_id = &uuid::Uuid::new_v4().simple().to_string()[..6];
                let branch = format!("gestu/sub-cli-{short_id}");
                let wt_dir = top.join(".gestu-worktrees").join(format!("sub-{short_id}"));
                let top_c = top.clone();
                let wt_c = wt_dir.clone();
                let br_c = branch.clone();
                tokio::task::spawn_blocking(move || {
                    gestu_tools::git::create_worktree(&top_c, &wt_c, &br_c, None)
                })
                .await
                .map_err(|e| format!("Failed creating worktree: {e}"))??;
                gestu_tools::subagent::SubagentManager::global().register_worktree(
                    &req.agent_id,
                    &wt_dir,
                    &top,
                    &branch,
                    &data_dir,
                );
                resolved_repo_root = Some(top);
                created_branch = Some(branch);
                wt_dir
            } else {
                req.workspace_dir.clone()
            };

            let child_ctx = ToolContext {
                settings: base_reg.context.settings.clone(),
                data_dir: data_dir.clone(),
                workspace_dir: run_root.clone(),
                conversation_id: Some(format!("cli-sub-{}", req.agent_id)),
                unattended: true,
                pinned_notes: std::sync::Arc::clone(&base_reg.context.pinned_notes),
                http_client: base_reg.context.http_client.clone(),
                memory_store: std::sync::Arc::clone(&base_reg.context.memory_store),
                task_store: std::sync::Arc::clone(&base_reg.context.task_store),
                commitment_store: std::sync::Arc::clone(&base_reg.context.commitment_store),
                trust_ledger: std::sync::Arc::clone(&base_reg.context.trust_ledger),
                gates: None,
                attach_child_pid: None,
                subagent_mode: Some(req.mode.clone()),
                browser_profile: None,
            };
            let child_reg = base_reg.with_context(child_ctx);
            let is_shell_mode = req.mode == "shell";
            let full_access = child_reg.context.settings.is_full_access_mode();
            let is_local =
                gestu_llm::catalog::is_local_endpoint(&candidate.service, &candidate.credentials);
            let scope = DispatchScope {
                preset: if (is_worktree || is_shell_mode) && full_access {
                    SafetyPreset::FullAccess
                } else if is_worktree || is_shell_mode {
                    SafetyPreset::Standard
                } else {
                    SafetyPreset::Safe
                },
                root: run_root.clone(),
                max_wallclock_s: timeout_secs.min(300),
                unattended: true,
                depth: 1,
                allow_shell: true,
                allow_browser: false,
            };
            let (child_cat, child_loaded) =
                scope.with_catalog(|| child_reg.catalog_sections_for(is_local));
            let scoped = ScopedExecutor::new(child_reg, scope);
            let rt_ctx = ChatPromptRuntimeContext {
                platform: "Windows CLI Subagent".into(),
                model_id: candidate.credentials.model_id.clone(),
                provider_name: candidate.service.display_name.to_string(),
            };
            let mut sys_prompt = build_chat_system_prompt(&ChatSystemPromptParams {
                variant: Some(if is_local {
                    SystemPromptVariant::ChatLocal
                } else {
                    SystemPromptVariant::ChatRemote
                }),
                soul: "You are an isolated child subagent spawned by Gestu CLI. Be thorough, cite exact paths and line numbers, and return a concise summary.",
                has_tools: true,
                memory_enabled: false,
                scheduling_enabled: false,
                memory_instructions: "",
                general_memories: &[],
                preference_memories: &[],
                learning_memories: &[],
                error_memories: &[],
                heartbeat_additions: &[],
                shared_folders: &[run_root.display().to_string()],
                on_managed_route: false,
                tool_catalog_section: child_cat.as_deref(),
                loaded_tools_section: child_loaded.as_deref(),
                pinned_notes: None,
                runtime: Some(&rt_ctx),
                dynamic_ui: false,
                vector_art: false,
                email_accounts: Vec::new(),
                last_ui_issues: None,
                last_widget_report: None,
                ..Default::default()
            });
            if let Some(ws_inst) = gestu_tools::harness::render_workspace_instructions(&run_root) {
                sys_prompt.push_str("\n\n");
                sys_prompt.push_str(&ws_inst);
            }
            let team_id = req.parent_conversation_id.as_deref().unwrap_or("default");
            let team_block = gestu_tools::team::TeamHub::global().format_team_coordination_block(
                team_id,
                &req.agent_id,
                gestu_tools::subagent::SubagentManager::global(),
            );
            sys_prompt.push_str("\n\n");
            sys_prompt.push_str(&team_block);

            let prior_len = req.prior_history.len();
            let mut hist = req.prior_history;
            hist.push(ChatMessage {
                id: uuid::Uuid::new_v4().to_string(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text(req.prompt.clone())],
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            });

            let start = std::time::Instant::now();
            let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
            let cancel_timer_tx = cancel_tx.clone();
            let budget = timeout_secs.min(300);
            let timed_out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let timed_out_t = std::sync::Arc::clone(&timed_out);
            let timer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(budget)).await;
                timed_out_t.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = cancel_timer_tx.send(true);
            });
            let ext_bridge = req.cancel_rx.map(|mut ext_rx| {
                let tx = cancel_tx.clone();
                tokio::spawn(async move {
                    if *ext_rx.borrow() {
                        let _ = tx.send(true);
                        return;
                    }
                    while ext_rx.changed().await.is_ok() {
                        if *ext_rx.borrow() {
                            let _ = tx.send(true);
                            break;
                        }
                    }
                })
            });

            let mut peer_rx = gestu_tools::subagent::SubagentManager::global()
                .attach_peer_channel(&req.agent_id);
            let turn = engine
                .run_turn_with_options(
                    TurnParams {
                        candidates: vec![candidate],
                        history: hist,
                        system_prompt: Some(sys_prompt),
                        request_timeout: Some(Duration::from_secs(budget)),
                        allow_tools: true,
                    },
                    Some(&scoped),
                    None,
                    Some(&cancel_rx),
                    TurnOptions {
                        dry_run: Some(false),
                        steering_rx: Some(&mut peer_rx),
                        ..Default::default()
                    },
                )
                .await;
            timer.abort();
            if let Some(h) = ext_bridge {
                h.abort();
            }

            let out_hist = turn.map_err(|e| {
                if timed_out.load(std::sync::atomic::Ordering::SeqCst) {
                    format!("CLI subagent '{}' timed out after {}s.", req.role, budget)
                } else {
                    format!("CLI subagent '{}' failed: {e}", req.role)
                }
            })?;
            let summary = out_hist
                .iter()
                .rev()
                .find(|m| m.role == ChatRole::Assistant && !m.text().trim().is_empty())
                .map(|m| m.text())
                .unwrap_or_else(|| "(subagent returned empty response)".to_string());
            let tool_calls = out_hist[prior_len..]
                .iter()
                .filter(|m| m.role == ChatRole::Tool)
                .count();
            let changed = if is_worktree {
                let wt_s = run_root.clone();
                tokio::task::spawn_blocking(move || {
                    gestu_tools::git::status_porcelain(&wt_s)
                        .ok()
                        .map(|v| v.join("\n"))
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            Ok(json!({
                "success": true,
                "role": req.role,
                "mode": req.mode,
                "workspace": run_root.display().to_string(),
                "repo_root": resolved_repo_root.as_ref().map(|p| p.display().to_string()),
                "branch": created_branch,
                "changed_files": changed,
                "tool_calls": tool_calls,
                "elapsed_ms": start.elapsed().as_millis() as i64,
                "summary": summary,
                "_history": out_hist,
            }))
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn run_standalone_exec(
    mut prompt: String,
    cwd: Option<PathBuf>,
    preset_str: String,
    shell_sandbox_arg: Option<String>,
    resume_arg: Option<String>,
    endpoint_arg: Option<String>,
    api_key_arg: Option<String>,
    model_arg: Option<String>,
    thinking_arg: Option<String>,
    output_format: String,
    dry_run: bool,
    timeout_secs: u64,
) -> i32 {
    if prompt.trim() == "-" {
        prompt.clear();
    }
    let prompt_provided = !prompt.trim().is_empty();
    if let Some(piped) = read_piped_stdin(prompt_provided) {
        if prompt.trim().is_empty() {
            prompt = piped;
        } else {
            prompt = format!("{prompt}\n\n<stdin>\n{piped}\n</stdin>");
        }
    }
    if prompt.trim().is_empty() {
        eprintln!("exec/-p requires a prompt argument or piped stdin.\n\n{USAGE}");
        return 2;
    }

    let workspace =
        cwd.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let workspace = strip_verbatim_prefix(std::fs::canonicalize(&workspace).unwrap_or(workspace));
    let preset = parse_safety_preset(&preset_str);

    let endpoint = endpoint_arg
        .or_else(|| std::env::var("GESTU_ENDPOINT").ok())
        .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8190/v1".to_string());
    let api_key = api_key_arg
        .or_else(|| std::env::var("GESTU_API_KEY").ok())
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .unwrap_or_default();
    let model_id = model_arg
        .or_else(|| std::env::var("GESTU_MODEL").ok())
        .unwrap_or_else(|| "local-model".to_string());

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to start runtime: {e}");
            return 1;
        }
    };

    rt.block_on(async move {
        use std::sync::Arc;
        use gestu_crypto::InMemorySettings;
        use gestu_llm::catalog::service_by_id;
        use gestu_llm::engine::{
            ChatTurnEngine, ProviderCandidate, TurnEvent, TurnOptions, TurnParams,
        };
        use gestu_llm::prompt::{
            ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant,
            build_chat_system_prompt,
        };
        use gestu_llm::stream::ServiceCredentials;
        use gestu_storage::models::{ChatMessage, ChatRole, MessagePart, SafetyPreset};
        use gestu_storage::settings::AppSettings;
        use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};
        use gestu_tools::dispatch::{DispatchScope, ScopedExecutor};
        use gestu_tools::registry::{ToolContext, ToolRegistry};
        use gestu_tools::skills::SkillManager;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        if preset == SafetyPreset::FullAccess {
            settings.set_full_access_mode(true);
        }
        if let Some(sb) = shell_sandbox_arg.as_deref() {
            settings.set_shell_sandbox_mode(sb);
        }
        let data_dir = default_cli_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);

        let (session_id, mut prior_history) = if let Some(sel) = resume_arg.as_deref() {
            match load_cli_session(&data_dir, sel) {
                Ok(s) => (s.session_id, s.history),
                Err(e) => {
                    if output_format == "json" || output_format == "stream-json" {
                        println!("{}", json!({ "type": "error", "ok": false, "error": e }));
                    } else {
                        eprintln!("Error: {e}");
                    }
                    return 2;
                }
            }
        } else {
            (
                format!("cli-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                Vec::new(),
            )
        };

        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(timeout_secs))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let conv_id = session_id.clone();
        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: data_dir.clone(),
            workspace_dir: workspace.clone(),
            conversation_id: Some(conv_id.clone()),
            unattended: true,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: http_client.clone(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings.clone())),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        });
        let base_reg = std::sync::Arc::new(ToolRegistry::new(ctx.clone(), gestu_tools::all_builtin_tools()));
        let root_ctx = ToolContext {
            settings: settings.clone(),
            data_dir: data_dir.clone(),
            workspace_dir: workspace.clone(),
            conversation_id: Some(conv_id),
            unattended: true,
            pinned_notes: Arc::clone(&ctx.pinned_notes),
            http_client: http_client.clone(),
            memory_store: Arc::clone(&ctx.memory_store),
            task_store: Arc::clone(&ctx.task_store),
            commitment_store: Arc::clone(&ctx.commitment_store),
            trust_ledger: Arc::clone(&ctx.trust_ledger),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        };
        let registry = base_reg.with_context(root_ctx);
        let sub_base_reg = std::sync::Arc::clone(&base_reg);
        let scope = DispatchScope {
            preset,
            root: workspace.clone(),
            max_wallclock_s: timeout_secs,
            unattended: true,
            depth: 0,
            allow_shell: false,
            allow_browser: false,
        };
        let scoped = ScopedExecutor::new(registry, scope);

        let svc = service_by_id("openai-compatible");
        let thinking_effort = thinking_arg
            .or_else(|| std::env::var("GESTU_THINKING").ok())
            .map(|s| gestu_llm::stream::ThinkingDepth::from_wire(&s).wire_value().to_string())
            .unwrap_or_default();
        let creds = ServiceCredentials {
            api_key,
            base_url: endpoint.clone(),
            model_id: model_id.clone(),
            thinking_effort,
            ..Default::default()
        };
        let candidate = ProviderCandidate {
            instance_id: "cli-standalone".into(),
            service: svc.clone(),
            credentials: creds.clone(),
            fallback_display_name: None,
        };
        let engine = ChatTurnEngine::new(http_client.clone(), None)
            .with_settings(settings.clone())
            .with_trace_dir(data_dir.join("logs"));
        gestu_tools::subagent::install_subagent_runner(Arc::new(CliSubagentRunner {
            engine: engine.clone(),
            base_registry: sub_base_reg,
            candidate: candidate.clone(),
            data_dir: data_dir.clone(),
            timeout_secs,
        }));
        let is_local = gestu_llm::catalog::is_local_endpoint(&svc, &creds);
        let rt_ctx = ChatPromptRuntimeContext {
            platform: "Windows CLI".into(),
            model_id: model_id.clone(),
            provider_name: svc.display_name.to_string(),
        };
        let mut sys_prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(if is_local {
                SystemPromptVariant::ChatLocal
            } else {
                SystemPromptVariant::ChatRemote
            }),
            soul: "You are Gestu CLI, an autonomous software engineering agent running headlessly in the user's workspace. Verify work with tools, cite exact file paths and line numbers, and be concise.",
            has_tools: true,
            memory_enabled: false,
            scheduling_enabled: false,
            memory_instructions: "",
            general_memories: &[],
            preference_memories: &[],
            learning_memories: &[],
            error_memories: &[],
            heartbeat_additions: &[],
            shared_folders: &[workspace.display().to_string()],
            on_managed_route: false,
            tool_catalog_section: None,
            loaded_tools_section: None,
            pinned_notes: None,
            runtime: Some(&rt_ctx),
            dynamic_ui: false,
            vector_art: false,
            email_accounts: Vec::new(),
            last_ui_issues: None,
            last_widget_report: None,
            ..Default::default()
        });
        sys_prompt.push_str(&format!(
            "\n\n## Active CLI Workspace\n- Directory: {}\n- Safety preset: {} ({})\n",
            workspace.display(),
            preset.id(),
            preset.layman_summary(),
        ));
        if let Some(ws_inst) = gestu_tools::harness::render_workspace_instructions(&workspace) {
            sys_prompt.push_str("\n\n");
            sys_prompt.push_str(&ws_inst);
        }
        let skill_mgr = SkillManager::new(settings.clone(), data_dir.clone(), Some(workspace.clone()));
        if let Some(skill_sec) = skill_mgr.render_prompt_section_for(Some(&prompt), is_local) {
            sys_prompt.push_str("\n\n");
            sys_prompt.push_str(&skill_sec);
        }

        let user_msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(prompt)],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };
        prior_history.push(user_msg);

        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
        let fmt_ev = output_format.clone();
        let printer = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                if fmt_ev == "stream-json" {
                    let line = match ev {
                        TurnEvent::Status(s) => Some(json!({ "type": "status", "message": s })),
                        TurnEvent::TextDelta(t) => Some(json!({ "type": "text_delta", "delta": t })),
                        TurnEvent::ToolCallStarted { id, name, arguments } => Some(json!({
                            "type": "tool_start",
                            "id": id,
                            "name": name,
                            "arguments": arguments
                        })),
                        TurnEvent::ToolCallFinished { id, name, content, duration_ms, succeeded } => {
                            let preview: String = content.chars().take(400).collect();
                            Some(json!({
                                "type": "tool_end",
                                "id": id,
                                "name": name,
                                "duration_ms": duration_ms,
                                "succeeded": succeeded,
                                "preview": preview,
                            }))
                        }
                        TurnEvent::Failed(e) => Some(json!({ "type": "error", "error": e })),
                        _ => None,
                    };
                    if let Some(v) = line {
                        println!("{v}");
                    }
                }
            }
        });

        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(timeout_secs)).await;
            let _ = cancel_tx.send(true);
        });

        let turn_hooks = gestu_tools::hooks::WorkspaceTurnHooks::new(
            workspace.clone(),
            data_dir.clone(),
            !matches!(preset, SafetyPreset::Safe),
            settings.total_privacy_mode(),
        );
        let turn = engine
            .run_turn_with_options(
                TurnParams {
                    candidates: vec![candidate],
                    history: prior_history,
                    system_prompt: Some(sys_prompt),
                    request_timeout: Some(Duration::from_secs(timeout_secs)),
                    allow_tools: true,
                },
                Some(&scoped),
                Some(&ev_tx),
                Some(&cancel_rx),
                TurnOptions {
                    dry_run: Some(dry_run),
                    hooks: Some(&turn_hooks),
                    ..Default::default()
                },
            )
            .await;
        timer.abort();
        drop(ev_tx);
        let _ = printer.await;

        match turn {
            Ok(history) => {
                save_cli_session(
                    &data_dir,
                    &PersistedCliSession {
                        session_id: session_id.clone(),
                        workspace: workspace.display().to_string(),
                        model: model_id.clone(),
                        preset: preset.id().to_string(),
                        updated_at_ms: chrono::Utc::now().timestamp_millis(),
                        history: history.clone(),
                    },
                );
                let answer = history
                    .iter()
                    .rev()
                    .find(|m| m.role == ChatRole::Assistant && !m.text().trim().is_empty())
                    .map(|m| m.text())
                    .unwrap_or_default();
                let tool_calls = history
                    .iter()
                    .filter(|m| m.role == ChatRole::Tool)
                    .count();
                match output_format.as_str() {
                    "json" => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "session_id": session_id,
                                "workspace": workspace.display().to_string(),
                                "preset": preset.id(),
                                "endpoint": endpoint,
                                "model": model_id,
                                "tool_calls": tool_calls,
                                "answer": answer,
                            }))
                            .unwrap_or_default()
                        );
                    }
                    "stream-json" => {
                        println!(
                            "{}",
                            json!({
                                "type": "result",
                                "ok": true,
                                "session_id": session_id,
                                "tool_calls": tool_calls,
                                "answer": answer,
                            })
                        );
                    }
                    _ => println!("{answer}"),
                }
                0
            }
            Err(e) => {
                if output_format == "json" || output_format == "stream-json" {
                    println!("{}", json!({ "type": "error", "ok": false, "error": e.to_string() }));
                } else {
                    eprintln!("Error: {e}");
                }
                1
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_and_flags() {
        assert_eq!(
            parse_args(&["status".into()]).unwrap(),
            (false, Command::Status)
        );
        assert_eq!(
            parse_args(&["--json".into(), "projects".into()]).unwrap(),
            (true, Command::Projects)
        );
        assert_eq!(
            parse_args(&["projects".into(), "--json".into()]).unwrap(),
            (true, Command::Projects)
        );
    }

    #[test]
    fn parse_dispatch_variants() {
        let (_, c) = parse_args(&[
            "dispatch".into(),
            "p1".into(),
            "fix".into(),
            "the".into(),
            "bug".into(),
        ])
        .unwrap();
        assert_eq!(
            c,
            Command::Dispatch {
                project_id: "p1".into(),
                title: None,
                prompt: "fix the bug".into(),
                preset: None,
            }
        );
        let (_, c) = parse_args(&[
            "dispatch".into(),
            "p1".into(),
            "--preset".into(),
            "safe".into(),
            "--title".into(),
            "T".into(),
            "do".into(),
            "it".into(),
        ])
        .unwrap();
        assert_eq!(
            c,
            Command::Dispatch {
                project_id: "p1".into(),
                title: Some("T".into()),
                prompt: "do it".into(),
                preset: Some("safe".into()),
            }
        );
        assert!(parse_args(&["dispatch".into(), "p1".into()]).is_err());
        assert!(parse_args(&["dispatch".into()]).is_err());
    }

    #[test]
    fn parse_approve_variants() {
        let (_, c) =
            parse_args(&["approve".into(), "action".into(), "7".into(), "yes".into()]).unwrap();
        assert_eq!(
            c,
            Command::Approve {
                gate: "action".into(),
                id: 7,
                approved: true
            }
        );
        let (_, c) =
            parse_args(&["approve".into(), "memory".into(), "3".into(), "no".into()]).unwrap();
        assert_eq!(
            c,
            Command::Approve {
                gate: "memory".into(),
                id: 3,
                approved: false
            }
        );
        assert!(
            parse_args(&["approve".into(), "action".into(), "x".into(), "yes".into()]).is_err()
        );
        assert!(
            parse_args(&[
                "approve".into(),
                "action".into(),
                "1".into(),
                "maybe".into()
            ])
            .is_err()
        );
    }

    #[test]
    fn parse_unknown_and_missing() {
        assert!(parse_args(&[]).is_err());
        assert!(parse_args(&["frobnicate".into()]).is_err());
        assert!(parse_args(&["tasks".into()]).is_err());
        assert!(parse_args(&["goto".into()]).is_err());
    }

    #[test]
    fn parse_browser_and_bot_variants() {
        let (_, c) = parse_args(&[
            "browser".into(),
            "navigate".into(),
            "example.com".into(),
            "docs".into(),
        ])
        .unwrap();
        assert_eq!(c, Command::BrowserNavigate("example.com docs".into()));
        assert!(parse_args(&["browser".into()]).is_err());
        assert!(parse_args(&["browser".into(), "navigate".into()]).is_err());
        assert!(parse_args(&["browser".into(), "open".into(), "x".into()]).is_err());
        let (_, c) = parse_args(&["bot".into(), "hook-url".into()]).unwrap();
        assert_eq!(c, Command::BotHookUrl);
        assert!(parse_args(&["bot".into()]).is_err());
        assert!(parse_args(&["bot".into(), "status".into()]).is_err());
        let out = fmt_bot_hook_url(
            r#"{"ok":true,"hook_url":"https://api.gestu.ca/relay/bot/hook/abc/<BOT_SHARED_SECRET>"}"#,
        );
        assert!(out.starts_with("https://api.gestu.ca/relay/bot/hook/abc/"));
        assert!(out.contains("BOT_SHARED_SECRET"));
        assert_eq!(
            fmt_bot_hook_url(r#"{"ok":true}"#),
            "No bot hook URL available."
        );
    }

    #[test]
    fn bodies_are_exact() {
        assert_eq!(
            dispatch_body("p1", &None, "fix it", &None),
            r#"{"project_id":"p1","prompt":"fix it"}"#
        );
        assert_eq!(
            dispatch_body("p1", &Some("T".into()), "fix it", &Some("safe".into())),
            r#"{"project_id":"p1","prompt":"fix it","title":"T","preset":"safe"}"#
        );
        assert_eq!(
            approve_body("root", 9, true),
            r#"{"gate":"root","id":9,"approve":true}"#
        );
    }

    #[test]
    fn formatters_handle_empty_and_rows() {
        assert!(fmt_projects(r#"{"ok":true,"projects":[]}"#).contains("No projects"));
        let rows = fmt_projects(r#"{"projects":[{"id":"p1","name":"Alpha"}]}"#);
        assert!(rows.contains("p1") && rows.contains("Alpha"), "{rows}");
        assert!(fmt_tasks(r#"{"tasks":[]}"#).contains("No jobs"));
        let t = fmt_tasks(r#"{"tasks":[{"id":"t1","title":"Fix bug","status":"queued"}]}"#);
        assert!(
            t.contains("queued") && t.contains("Fix bug") && t.contains("t1"),
            "{t}"
        );
        assert!(
            fmt_needs_you(r#"{"approvals":0,"awaiting_review":0,"pending":[]}"#)
                .contains("All clear")
        );
        let n = fmt_needs_you(
            r#"{"approvals":1,"awaiting_review":2,"pending":[{"gate":"action","id":5,"summary":"Run command"}]}"#,
        );
        assert!(
            n.contains("1 waiting") && n.contains("2 ready") && n.contains("[action #5]"),
            "{n}"
        );
    }

    #[test]
    fn approve_outcome_text_matches_intent() {
        assert_eq!(approve_outcome_text(true, true), "Request approved.");
        assert_eq!(approve_outcome_text(false, true), "Request denied.");
        assert_eq!(
            approve_outcome_text(true, false),
            "That request is no longer waiting."
        );
        assert_eq!(
            approve_outcome_text(false, false),
            "That request is no longer waiting."
        );
    }

    #[test]
    fn approve_json_shape_unchanged() {
        // --json mode prints the server body pretty-printed but otherwise
        // verbatim: {ok, resolved} with `resolved` as a bool.
        for (body, resolved) in [
            (r#"{"ok":true,"resolved":true}"#, true),
            (r#"{"ok":true,"resolved":false}"#, false),
        ] {
            let pretty = json_pretty(body);
            let v: Value = serde_json::from_str(&pretty).unwrap();
            assert_eq!(v, serde_json::from_str::<Value>(body).unwrap(), "{pretty}");
            assert_eq!(
                v.get("ok").and_then(|x| x.as_bool()),
                Some(true),
                "{pretty}"
            );
            assert_eq!(
                v.get("resolved").and_then(|x| x.as_bool()),
                Some(resolved),
                "{pretty}"
            );
        }
        // Request body shape is also unchanged.
        assert_eq!(
            approve_body("action", 42, false),
            r#"{"gate":"action","id":42,"approve":false}"#
        );
    }

    #[test]
    fn server_error_extraction() {
        assert_eq!(
            server_error(r#"{"ok":false,"error":"nope"}"#).as_deref(),
            Some("nope")
        );
        assert_eq!(server_error(r#"{"ok":true}"#), None);
        assert_eq!(server_error("not json"), None);
    }

    #[test]
    fn port_file_resolution_prefers_home_then_localappdata_then_profile() {
        let joined = |parts: &[&str]| parts.iter().collect::<PathBuf>();
        assert_eq!(
            port_file_in(Some("C:\\home"), Some("C:\\local"), Some("C:\\users\\u")),
            Some(joined(&["C:\\home", "debug.port"]))
        );
        assert_eq!(
            port_file_in(None, Some("C:\\local"), Some("C:\\users\\u")),
            Some(joined(&["C:\\local", "Gestu Data", "debug.port"]))
        );
        assert_eq!(
            port_file_in(None, None, Some("C:\\users\\u")),
            Some(joined(&[
                "C:\\users\\u",
                "AppData",
                "Local",
                "Gestu Data",
                "debug.port"
            ]))
        );
        assert_eq!(port_file_in(Some(""), None, None), None);
        assert_eq!(port_file_in(None, None, None), None);
    }

    #[test]
    fn port_file_parse() {
        let dir = std::env::temp_dir().join(format!("gestu-cli-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("debug.port");
        std::fs::write(&f, "PORT=12345\nTOKEN=abc123\n").unwrap();
        assert_eq!(read_port_file(&f).unwrap(), (12345, "abc123".into()));
        std::fs::write(&f, "garbage\n").unwrap();
        assert!(read_port_file(&f).is_err());
        assert!(read_port_file(&dir.join("missing.port")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_standalone_exec_and_print_flags() {
        let (_, c) = parse_args(&[
            "-p".into(),
            "--cwd".into(),
            "C:\\repo".into(),
            "--preset".into(),
            "standard".into(),
            "--shell-sandbox".into(),
            "workspace-write".into(),
            "--resume".into(),
            "last".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--endpoint".into(),
            "http://127.0.0.1:8190/v1".into(),
            "--thinking".into(),
            "off".into(),
            "--dry-run".into(),
            "fix".into(),
            "tests".into(),
        ])
        .unwrap();
        assert_eq!(
            c,
            Command::Exec {
                prompt: "fix tests".into(),
                cwd: Some(PathBuf::from("C:\\repo")),
                preset: "standard".into(),
                shell_sandbox: Some("workspace-write".into()),
                resume: Some("last".into()),
                endpoint: Some("http://127.0.0.1:8190/v1".into()),
                api_key: None,
                model: None,
                thinking: Some("off".into()),
                output_format: "stream-json".into(),
                dry_run: true,
                timeout_secs: 300,
            }
        );
        assert_eq!(
            parse_args(&["sessions".into()]).unwrap(),
            (false, Command::Sessions)
        );
        assert!(
            parse_args(&[
                "exec".into(),
                "--output-format".into(),
                "xml".into(),
                "hi".into()
            ])
            .is_err()
        );
    }

    #[test]
    fn cli_sessions_persist_and_resume_latest() {
        let dir =
            std::env::temp_dir().join(format!("gestu-cli-sess-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        save_cli_session(
            &dir,
            &PersistedCliSession {
                session_id: "cli-older".into(),
                workspace: "C:\\a".into(),
                model: "m1".into(),
                preset: "safe".into(),
                updated_at_ms: 1000,
                history: Vec::new(),
            },
        );
        save_cli_session(
            &dir,
            &PersistedCliSession {
                session_id: "cli-newer".into(),
                workspace: "C:\\b".into(),
                model: "m2".into(),
                preset: "standard".into(),
                updated_at_ms: 2000,
                history: Vec::new(),
            },
        );
        assert_eq!(
            load_cli_session(&dir, "last").unwrap().session_id,
            "cli-newer"
        );
        assert_eq!(
            load_cli_session(&dir, "cli-older").unwrap().workspace,
            "C:\\a"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
