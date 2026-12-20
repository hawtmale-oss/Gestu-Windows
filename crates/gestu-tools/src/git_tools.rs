//! Native argv-based Git agent tools backed by [`crate::git`].
//!
//! Exposing read-only git inspection (`git_status`, `git_diff`, `git_log`, `git_show`) as
//! first-class `ReadOnly` tools lets coding agents inspect repository state even under
//! `SafetyPreset::Safe` or unattended `Standard` dispatches where `execute_shell_command` is
//! denied. Mutating `git_commit` is `World` and action-gated.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};

use crate::gates::DestructiveActionType;
use crate::git;
use crate::registry::{Tool, ToolContext, ToolEffect};

const MAX_GIT_OUTPUT_BYTES: usize = 128 * 1024;
const GIT_TOOL_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn resolve_repo_dir(ctx: &ToolContext, path_arg: Option<&str>) -> Result<PathBuf, String> {
    let base = &ctx.workspace_dir;
    let candidate = match path_arg.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let p = PathBuf::from(raw);
            if p.is_absolute() { p } else { base.join(p) }
        }
        None => base.clone(),
    };
    let canon_base = std::fs::canonicalize(base).unwrap_or_else(|_| base.clone());
    let canon = std::fs::canonicalize(&candidate)
        .map_err(|e| format!("Path '{}' not found: {e}", candidate.display()))?;
    if !canon.starts_with(&canon_base) {
        return Err(format!(
            "Path '{}' is outside workspace '{}'.",
            candidate.display(),
            base.display()
        ));
    }
    Ok(if canon.is_file() {
        canon.parent().unwrap_or(&canon).to_path_buf()
    } else {
        canon
    })
}

fn validate_safe_arg(val: &str, label: &str) -> Result<(), String> {
    let t = val.trim();
    if t.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if t.starts_with('-') {
        return Err(format!("{label} must not start with '-'"));
    }
    if t.chars().any(|c| c.is_control()) {
        return Err(format!("{label} contains control characters"));
    }
    Ok(())
}

fn run_git_raw(repo: &Path, args: &[OsString]) -> Result<(bool, String, String), String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn git: {e}"))?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_handle =
        std::thread::spawn(move || read_bounded(out_pipe.take(), MAX_GIT_OUTPUT_BYTES));
    let err_handle = std::thread::spawn(move || read_bounded(err_pipe.take(), 32 * 1024));

    let deadline = Instant::now() + GIT_TOOL_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("git command timed out after 30s".into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(format!("Failed waiting on git: {e}"));
            }
        }
    };
    let (out_bytes, out_trunc) = out_handle.join().unwrap_or_default();
    let (err_bytes, _) = err_handle.join().unwrap_or_default();
    let mut stdout = String::from_utf8_lossy(&out_bytes).into_owned();
    if out_trunc {
        stdout.push_str("\n... [output truncated at 128 KiB]");
    }
    let stderr = String::from_utf8_lossy(&err_bytes).into_owned();
    Ok((status.success(), stdout, stderr))
}

fn read_bounded<R: std::io::Read>(reader: Option<R>, cap: usize) -> (Vec<u8>, bool) {
    let Some(mut r) = reader else {
        return (Vec::new(), false);
    };
    let mut out = Vec::with_capacity(cap.min(8192));
    let mut buf = [0u8; 4096];
    let mut trunc = false;
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < cap {
                    let take = (cap - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                    if take < n {
                        trunc = true;
                    }
                } else {
                    trunc = true;
                }
            }
        }
    }
    (out, trunc)
}

// --- 1. git_status -----------------------------------------------------------

pub struct GitStatusTool;

impl Tool for GitStatusTool {
    fn id(&self) -> &'static str {
        "git_status"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect git status (branch, HEAD, modified/staged/untracked) without spawning a shell.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repo subdir" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        let path_arg = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Box::pin(async move {
            let repo = match resolve_repo_dir(ctx, path_arg.as_deref()) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            tokio::task::spawn_blocking(move || {
                let top = match git::top_level(&repo) {
                    Ok(t) => t,
                    Err(e) => return json!({ "success": false, "error": e }),
                };
                let branch = git::current_branch(&top).ok().flatten();
                let head = git::head_sha(&top).ok();
                let status = git::status_porcelain(&top).unwrap_or_default();
                let untracked = git::untracked_files(&top).unwrap_or_default();
                let dirty = git::is_dirty(&top).unwrap_or(!status.is_empty());
                json!({
                    "success": true,
                    "repo_root": top.display().to_string(),
                    "branch": branch.unwrap_or_else(|| "HEAD (detached)".into()),
                    "head_sha": head,
                    "dirty": dirty,
                    "porcelain": status.join("\n"),
                    "untracked": untracked,
                })
            })
            .await
            .unwrap_or_else(|e| json!({ "success": false, "error": e.to_string() }))
        })
    }
}

// --- 2. git_diff -------------------------------------------------------------

pub struct GitDiffTool;

impl Tool for GitDiffTool {
    fn id(&self) -> &'static str {
        "git_diff"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Show unified git diff (working tree, staged, or vs `base_ref`).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "staged": { "type": "boolean", "description": "Staged (--cached) changes" },
                    "base_ref": { "type": "string", "description": "Base ref/range (e.g. 'main...HEAD')" },
                    "stat_only": { "type": "boolean", "description": "--stat summary only" },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Path filters" },
                    "path": { "type": "string", "description": "Repo subdir" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        let staged = args
            .get("staged")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let stat_only = args
            .get("stat_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let base_ref = args
            .get("base_ref")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let paths: Vec<String> = args
            .get("paths")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        x.as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let path_arg = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Box::pin(async move {
            let repo = match resolve_repo_dir(ctx, path_arg.as_deref()) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            if let Some(ref br) = base_ref
                && let Err(e) = validate_safe_arg(br, "base_ref")
            {
                return json!({ "success": false, "error": e });
            }
            tokio::task::spawn_blocking(move || {
                let mut argv = vec![OsString::from("diff"), OsString::from("--no-color")];
                if staged {
                    argv.push(OsString::from("--cached"));
                }
                if stat_only {
                    argv.push(OsString::from("--stat"));
                }
                if let Some(ref br) = base_ref {
                    argv.push(OsString::from(br));
                }
                if !paths.is_empty() {
                    argv.push(OsString::from("--"));
                    for p in &paths {
                        argv.push(OsString::from(p));
                    }
                }
                match run_git_raw(&repo, &argv) {
                    Ok((true, stdout, _)) => json!({
                        "success": true,
                        "empty": stdout.trim().is_empty(),
                        "diff": stdout,
                    }),
                    Ok((false, _, stderr)) => json!({ "success": false, "error": stderr.trim() }),
                    Err(e) => json!({ "success": false, "error": e }),
                }
            })
            .await
            .unwrap_or_else(|e| json!({ "success": false, "error": e.to_string() }))
        })
    }
}

// --- 3. git_log --------------------------------------------------------------

pub struct GitLogTool;

impl Tool for GitLogTool {
    fn id(&self) -> &'static str {
        "git_log"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Show recent git commit history.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Commits (1..100, default 15)" },
                    "stat": { "type": "boolean", "description": "Include --stat" },
                    "file_path": { "type": "string", "description": "Filter by path" },
                    "path": { "type": "string", "description": "Repo subdir" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n.clamp(1, 100))
            .unwrap_or(15);
        let stat = args.get("stat").and_then(|v| v.as_bool()).unwrap_or(false);
        let file_path = args
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let path_arg = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Box::pin(async move {
            let repo = match resolve_repo_dir(ctx, path_arg.as_deref()) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            tokio::task::spawn_blocking(move || {
                let mut argv = vec![
                    OsString::from("log"),
                    OsString::from(format!("-n{limit}")),
                    OsString::from("--no-color"),
                    OsString::from("--format=%h | %ad | %an | %s"),
                    OsString::from("--date=short"),
                ];
                if stat {
                    argv.push(OsString::from("--stat"));
                }
                if let Some(ref fp) = file_path {
                    argv.push(OsString::from("--"));
                    argv.push(OsString::from(fp));
                }
                match run_git_raw(&repo, &argv) {
                    Ok((true, stdout, _)) => json!({ "success": true, "log": stdout.trim_end() }),
                    Ok((false, _, stderr)) => json!({ "success": false, "error": stderr.trim() }),
                    Err(e) => json!({ "success": false, "error": e }),
                }
            })
            .await
            .unwrap_or_else(|e| json!({ "success": false, "error": e.to_string() }))
        })
    }
}

// --- 4. git_show -------------------------------------------------------------

pub struct GitShowTool;

impl Tool for GitShowTool {
    fn id(&self) -> &'static str {
        "git_show"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect a git commit by rev/SHA (default HEAD).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "rev": { "type": "string", "description": "Commit ref (default HEAD)" },
                    "stat_only": { "type": "boolean", "description": "--stat summary only" },
                    "path": { "type": "string", "description": "Repo subdir" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        let rev = args
            .get("rev")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD")
            .to_string();
        let stat_only = args
            .get("stat_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let path_arg = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Box::pin(async move {
            if let Err(e) = validate_safe_arg(&rev, "rev") {
                return json!({ "success": false, "error": e });
            }
            let repo = match resolve_repo_dir(ctx, path_arg.as_deref()) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            tokio::task::spawn_blocking(move || {
                let mut argv = vec![OsString::from("show"), OsString::from("--no-color")];
                if stat_only {
                    argv.push(OsString::from("--stat"));
                }
                argv.push(OsString::from(&rev));
                match run_git_raw(&repo, &argv) {
                    Ok((true, stdout, _)) => {
                        json!({ "success": true, "rev": rev, "output": stdout })
                    }
                    Ok((false, _, stderr)) => json!({ "success": false, "error": stderr.trim() }),
                    Err(e) => json!({ "success": false, "error": e }),
                }
            })
            .await
            .unwrap_or_else(|e| json!({ "success": false, "error": e.to_string() }))
        })
    }
}

// --- 5. git_commit -----------------------------------------------------------

pub struct GitCommitTool;

impl Tool for GitCommitTool {
    fn id(&self) -> &'static str {
        "git_commit"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Stage `paths` (or all if `stage_all: true`) and commit with `message`. Action-gated.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Files to stage" },
                    "stage_all": { "type": "boolean", "description": "git add -A if paths omitted" },
                    "path": { "type": "string", "description": "Repo subdir" }
                },
                "required": ["message"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(message) = args
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return json!({ "success": false, "error": "commit message is required" });
            };
            let stage_all = args
                .get("stage_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let paths: Vec<String> = args
                .get("paths")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            x.as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let repo = match resolve_repo_dir(ctx, args.get("path").and_then(|v| v.as_str())) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            if !ctx.unattended
                && let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::Other,
                        "Create git commit",
                        &message,
                        vec![
                            ("Message".into(), message.clone()),
                            ("Repository".into(), repo.display().to_string()),
                            (
                                "Staging".into(),
                                if !paths.is_empty() {
                                    paths.join(", ")
                                } else if stage_all {
                                    "all changes (git add -A)".into()
                                } else {
                                    "already staged files".into()
                                },
                            ),
                        ],
                        &message,
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined git_commit." });
            }
            tokio::task::spawn_blocking(move || {
                if !paths.is_empty() {
                    let mut argv = vec![OsString::from("add"), OsString::from("--")];
                    for p in &paths {
                        argv.push(OsString::from(p));
                    }
                    match run_git_raw(&repo, &argv) {
                        Ok((true, _, _)) => {}
                        Ok((false, _, stderr)) => {
                            return json!({ "success": false, "error": format!("git add failed: {}", stderr.trim()) });
                        }
                        Err(e) => return json!({ "success": false, "error": e }),
                    }
                } else if stage_all
                    && let Err(e) = git::add_all(&repo)
                {
                    return json!({ "success": false, "error": e });
                }
                match git::commit(&repo, &message) {
                    Ok(()) => {
                        let sha = git::head_sha(&repo).unwrap_or_default();
                        json!({ "success": true, "sha": sha, "message": message })
                    }
                    Err(e) => json!({ "success": false, "error": e }),
                }
            })
            .await
            .unwrap_or_else(|e| json!({ "success": false, "error": e.to_string() }))
        })
    }
}

pub fn git_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(GitStatusTool),
        Arc::new(GitDiffTool),
        Arc::new(GitLogTool),
        Arc::new(GitShowTool),
        Arc::new(GitCommitTool),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::AppSettings;
    use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};

    fn make_ctx(ws: PathBuf) -> ToolContext {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some("conv-git".into()),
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
        }
    }

    #[tokio::test]
    async fn git_tools_status_diff_commit_log_show_round_trip() {
        let base = std::env::temp_dir().join(format!("gestu-git-tools-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&base)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@gestu.local"]);
        run(&["config", "user.name", "Gestu Test"]);
        std::fs::write(base.join("a.txt"), "hello\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-m", "initial"]);

        std::fs::write(base.join("a.txt"), "hello world\n").unwrap();
        let ctx = make_ctx(base.clone());

        let st = GitStatusTool.execute(json!({}), &ctx).await;
        assert_eq!(st["success"], true);
        assert_eq!(st["dirty"], true);
        assert_eq!(st["branch"], "main");

        let df = GitDiffTool.execute(json!({}), &ctx).await;
        assert_eq!(df["success"], true);
        assert!(df["diff"].as_str().unwrap().contains("+hello world"));

        let cm = GitCommitTool
            .execute(
                json!({ "message": "update greeting", "paths": ["a.txt"] }),
                &ctx,
            )
            .await;
        assert_eq!(cm["success"], true);
        assert!(!cm["sha"].as_str().unwrap().is_empty());

        let lg = GitLogTool.execute(json!({ "limit": 5 }), &ctx).await;
        assert_eq!(lg["success"], true);
        assert!(lg["log"].as_str().unwrap().contains("update greeting"));

        let sh = GitShowTool
            .execute(json!({ "rev": "HEAD", "stat_only": true }), &ctx)
            .await;
        assert_eq!(sh["success"], true);
        assert!(sh["output"].as_str().unwrap().contains("a.txt"));

        // Reject flag injection in base_ref / rev.
        let bad = GitDiffTool
            .execute(json!({ "base_ref": "--output=evil" }), &ctx)
            .await;
        assert_eq!(bad["success"], false);

        let _ = std::fs::remove_dir_all(&base);
    }
}
