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

Commands:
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
  bot hook-url                             Print this desktop's bot ingress URL

Gestu Desktop must be running with --debug-server for these to work.";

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
    user_profile
        .filter(|s| !s.is_empty())
        .map(|p| PathBuf::from(p).join("AppData").join("Local").join("Gestu Data").join("debug.port"))
}

fn debug_port_file() -> Option<PathBuf> {
    port_file_in(
        std::env::var("GESTU_HOME").ok().as_deref(),
        std::env::var("LOCALAPPDATA").ok().as_deref(),
        std::env::var("USERPROFILE").ok().as_deref(),
    )
}

fn read_port_file(path: &std::path::Path) -> Result<(u16, String), String> {
    let text = std::fs::read_to_string(path).map_err(|_| {
        "Gestu isn't running. Start Gestu Desktop first.".to_string()
    })?;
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

fn http_request(port: u16, token: &str, method: &str, path: &str, body: Option<&str>) -> Result<Response, String> {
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
    v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string())
}

#[derive(Debug, PartialEq)]
enum Command {
    Status,
    Projects,
    Tasks(String),
    NeedsYou,
    Dispatch { project_id: String, title: Option<String>, prompt: String, preset: Option<String> },
    Approve { gate: String, id: u64, approved: bool },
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
        "status" => Command::Status,
        "projects" => Command::Projects,
        "needs-you" => Command::NeedsYou,
        "tasks" => {
            let id = rest.get(1).ok_or_else(|| usage_line("tasks needs a project_id"))?;
            Command::Tasks(id.to_string())
        }
        "goto" => {
            let route = rest.get(1).ok_or_else(|| usage_line("goto needs a route name"))?;
            Command::Goto(route.to_string())
        }
        "browser" => {
            match rest.get(1).map(|s| s.as_str()) {
                Some("navigate") => {
                    let url_parts: Vec<String> =
                        rest.iter().skip(2).map(|s| s.to_string()).collect();
                    if url_parts.is_empty() {
                        return Err(usage_line("browser navigate needs a URL"));
                    }
                    Command::BrowserNavigate(url_parts.join(" "))
                }
                _ => return Err(usage_line("browser needs a subcommand: navigate")),
            }
        }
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
            let gate = rest.get(1).ok_or_else(|| usage_line("approve needs a gate"))?.to_string();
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

fn dispatch_body(project_id: &str, title: &Option<String>, prompt: &str, preset: &Option<String>) -> String {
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
    let reviews = v.get("awaiting_review").and_then(|x| x.as_u64()).unwrap_or(0);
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
        Command::Tasks(pid) => http_request(port, &token, "GET", &format!("/tasks?project_id={pid}"), None),
        Command::NeedsYou => http_request(port, &token, "GET", "/needs-you", None),
        Command::Dispatch { project_id, title, prompt, preset } => http_request(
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
    };
    let resp = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if resp.status >= 400 {
        eprintln!("{}", server_error(&resp.body).unwrap_or_else(|| format!("Gestu returned HTTP {}", resp.status)));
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_and_flags() {
        assert_eq!(parse_args(&["status".into()]).unwrap(), (false, Command::Status));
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
        let (_, c) = parse_args(&["dispatch".into(), "p1".into(), "fix".into(), "the".into(), "bug".into()]).unwrap();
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
            "dispatch".into(), "p1".into(), "--preset".into(), "safe".into(),
            "--title".into(), "T".into(), "do".into(), "it".into(),
        ]).unwrap();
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
        let (_, c) = parse_args(&["approve".into(), "action".into(), "7".into(), "yes".into()]).unwrap();
        assert_eq!(c, Command::Approve { gate: "action".into(), id: 7, approved: true });
        let (_, c) = parse_args(&["approve".into(), "memory".into(), "3".into(), "no".into()]).unwrap();
        assert_eq!(c, Command::Approve { gate: "memory".into(), id: 3, approved: false });
        assert!(parse_args(&["approve".into(), "action".into(), "x".into(), "yes".into()]).is_err());
        assert!(parse_args(&["approve".into(), "action".into(), "1".into(), "maybe".into()]).is_err());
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
        let out = fmt_bot_hook_url(r#"{"ok":true,"hook_url":"https://api.gestu.ca/relay/bot/hook/abc/<BOT_SHARED_SECRET>"}"#);
        assert!(out.starts_with("https://api.gestu.ca/relay/bot/hook/abc/"));
        assert!(out.contains("BOT_SHARED_SECRET"));
        assert_eq!(fmt_bot_hook_url(r#"{"ok":true}"#), "No bot hook URL available.");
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
        assert!(t.contains("queued") && t.contains("Fix bug") && t.contains("t1"), "{t}");
        assert!(fmt_needs_you(r#"{"approvals":0,"awaiting_review":0,"pending":[]}"#).contains("All clear"));
        let n = fmt_needs_you(r#"{"approvals":1,"awaiting_review":2,"pending":[{"gate":"action","id":5,"summary":"Run command"}]}"#);
        assert!(n.contains("1 waiting") && n.contains("2 ready") && n.contains("[action #5]"), "{n}");
    }

    #[test]
    fn approve_outcome_text_matches_intent() {
        assert_eq!(approve_outcome_text(true, true), "Request approved.");
        assert_eq!(approve_outcome_text(false, true), "Request denied.");
        assert_eq!(approve_outcome_text(true, false), "That request is no longer waiting.");
        assert_eq!(approve_outcome_text(false, false), "That request is no longer waiting.");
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
            assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true), "{pretty}");
            assert_eq!(v.get("resolved").and_then(|x| x.as_bool()), Some(resolved), "{pretty}");
        }
        // Request body shape is also unchanged.
        assert_eq!(
            approve_body("action", 42, false),
            r#"{"gate":"action","id":42,"approve":false}"#
        );
    }

    #[test]
    fn server_error_extraction() {
        assert_eq!(server_error(r#"{"ok":false,"error":"nope"}"#).as_deref(), Some("nope"));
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
            Some(joined(&["C:\\users\\u", "AppData", "Local", "Gestu Data", "debug.port"]))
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
}
