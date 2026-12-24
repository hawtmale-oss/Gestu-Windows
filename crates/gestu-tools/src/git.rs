//! Minimal `git` worktree / status / diff helpers (S2a).
//!
//! Thin synchronous wrappers around the `git` CLI using argv-array spawns
//! (no shell), following the house timeout/capped-pipe pattern from
//! `powershell.rs`, adapted to `std::process` because this API is sync:
//! reader threads drain stdout/stderr (capped in memory, excess discarded
//! so the child never blocks on a full pipe) while the main thread polls
//! `try_wait` and kills the child on timeout.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const GIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Cap for captured stderr on ordinary commands (excess is drained/discarded).
const MAX_STDERR_BYTES: usize = 256 * 1024;
/// Cap for captured stdout on ordinary commands (excess is drained/discarded).
const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;
/// `diff_text` output cap: 512 KiB, truncated with a marker line beyond that.
const MAX_DIFF_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub head_sha: String,
}

struct GitOutput {
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
    success: bool,
    exit_code: Option<i32>,
}

/// Spawn a reader thread that stores at most `cap` bytes while draining the
/// rest, so a noisy child cannot grow memory without bound or stall on a
/// full pipe (same contract as `read_capped_stream` in `powershell.rs`).
fn spawn_capped_reader<R: Read + Send + 'static>(
    mut reader: R,
    cap: usize,
) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut out = Vec::with_capacity(cap.min(8192));
        let mut buf = [0u8; 8192];
        let mut truncated = false;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if out.len() < cap {
                        let keep = (cap - out.len()).min(n);
                        out.extend_from_slice(&buf[..keep]);
                        if keep < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
        (out, truncated)
    })
}

fn run_git(cwd: &Path, args: &[OsString], stdout_cap: usize) -> Result<GitOutput, String> {
    run_program("git", cwd, args, stdout_cap)
}

/// S13: same capped/timeout spawn for other CLIs (`gh`).
fn run_program(
    program: &str,
    cwd: &Path,
    args: &[OsString],
    stdout_cap: usize,
) -> Result<GitOutput, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run `{program} {}`: {e}", args_display(args)))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = stdout_pipe.map(|p| spawn_capped_reader(p, stdout_cap));
    let stderr_reader = stderr_pipe.map(|p| spawn_capped_reader(p, MAX_STDERR_BYTES));

    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_reader {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_reader {
                        let _ = h.join();
                    }
                    return Err(format!(
                        "`{program} {}` timed out after {}s",
                        args_display(args),
                        GIT_TIMEOUT.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "failed waiting for `{program} {}`: {e}",
                    args_display(args)
                ));
            }
        }
    };

    let (stdout, stdout_truncated) = stdout_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let (stderr, _stderr_truncated) = stderr_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok(GitOutput {
        stdout,
        stdout_truncated,
        stderr,
        success: status.success(),
        exit_code: status.code(),
    })
}

fn args_display(args: &[OsString]) -> String {
    args.iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn git_stdout(cwd: &Path, args: &[OsString]) -> Result<String, String> {
    git_stdout_capped(cwd, args, MAX_STDOUT_BYTES).map(|(out, _)| out)
}

fn git_stdout_capped(
    cwd: &Path,
    args: &[OsString],
    stdout_cap: usize,
) -> Result<(String, bool), String> {
    let out = run_git(cwd, args, stdout_cap)?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.success {
        Ok((stdout, out.stdout_truncated))
    } else {
        Err(error_from_output(&out, args))
    }
}

fn error_from_output(out: &GitOutput, args: &[OsString]) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let trimmed = stderr.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        match out.exit_code {
            Some(code) => format!("`git {}` exited with code {code}", args_display(args)),
            None => format!("`git {}` failed", args_display(args)),
        }
    }
}

/// Minimal ref validation: nonempty, no whitespace/control characters, and
/// no leading `-` (which git would parse as a flag rather than a ref).
fn validate_ref_arg(value: &str, what: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{what} must not be empty"));
    }
    if value.starts_with('-') {
        return Err(format!("invalid {what} {value:?}: must not start with '-'"));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "invalid {what} {value:?}: must not contain whitespace or control characters"
        ));
    }
    Ok(())
}

fn strings_to_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

pub fn create_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<GitWorktree, String> {
    validate_ref_arg(branch, "branch")?;
    if let Some(base) = base {
        validate_ref_arg(base, "base")?;
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create parent directory {}: {e}",
                parent.display()
            )
        })?;
    }

    let mut args: Vec<OsString> = strings_to_args(&["worktree", "add", "-b", branch]);
    args.push(path.as_os_str().to_owned());
    if let Some(base) = base {
        args.push(OsString::from(base));
    }
    git_stdout(repo, &args)?;

    let sha = head_sha(path).map_err(|e| {
        format!(
            "created worktree at {} but failed to resolve HEAD: {e}",
            path.display()
        )
    })?;
    Ok(GitWorktree {
        path: path.to_path_buf(),
        branch: branch.to_string(),
        head_sha: sha,
    })
}

pub fn list_worktrees(repo: &Path) -> Result<Vec<GitWorktree>, String> {
    let text = git_stdout(repo, &strings_to_args(&["worktree", "list", "--porcelain"]))?;
    Ok(parse_worktree_list(&text))
}

/// Parse `git worktree list --porcelain` output. Pure/helper so detached-HEAD
/// handling can be unit-tested without a repo.
fn parse_worktree_list(text: &str) -> Vec<GitWorktree> {
    let mut worktrees = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut head = String::new();
    let mut branch_ref: Option<String> = None;
    let mut detached = false;

    let flush = |worktrees: &mut Vec<GitWorktree>,
                 path: &mut Option<PathBuf>,
                 head: &mut String,
                 branch_ref: &mut Option<String>,
                 detached: &mut bool| {
        if let Some(p) = path.take() {
            let branch = if let Some(b) = branch_ref.take() {
                b.strip_prefix("refs/heads/").unwrap_or(&b).to_string()
            } else if *detached {
                if head.is_empty() {
                    "(detached)".to_string()
                } else {
                    head.get(..7).unwrap_or(head.as_str()).to_string()
                }
            } else {
                String::new()
            };
            worktrees.push(GitWorktree {
                path: p,
                branch,
                head_sha: std::mem::take(head),
            });
        } else {
            head.clear();
            branch_ref.take();
        }
        *detached = false;
    };

    for line in text.lines() {
        if line.is_empty() {
            flush(
                &mut worktrees,
                &mut path,
                &mut head,
                &mut branch_ref,
                &mut detached,
            );
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            flush(
                &mut worktrees,
                &mut path,
                &mut head,
                &mut branch_ref,
                &mut detached,
            );
            path = Some(PathBuf::from(rest));
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            head = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            branch_ref = Some(rest.trim().to_string());
        } else if line == "detached" {
            detached = true;
        }
        // `bare`, `locked ...`, `prunable ...` lines need no handling.
    }
    flush(
        &mut worktrees,
        &mut path,
        &mut head,
        &mut branch_ref,
        &mut detached,
    );
    worktrees
}

/// Deletes a local branch (`git branch -D <branch>`). Caller validates the
/// ref shape implicitly via git; force-delete so merged or not, the branch
/// goes (clear-finished cleanup of job branches).
pub fn delete_branch(repo: &Path, branch: &str) -> Result<(), String> {
    validate_ref_arg(branch, "branch")?;
    git_stdout(repo, &strings_to_args(&["branch", "-D", branch]))?;
    Ok(())
}

/// Merge `branch` into HEAD with an explicit merge commit
/// (`git merge --no-ff -m <message>`). Fallback for when ff-only is
/// impossible because the base branch advanced with unrelated commits
/// since the job branch forked. Caller must abort on failure.
pub fn merge_no_ff(repo: &Path, branch: &str, message: &str) -> Result<(), String> {
    validate_ref_arg(branch, "branch")?;
    let args = strings_to_args(&["merge", "--no-ff", "-m", message, branch]);
    git_stdout(repo, &args)?;
    Ok(())
}

/// Aborts an in-progress merge (`git merge --abort`), best-effort.
pub fn merge_abort(repo: &Path) {
    let args = strings_to_args(&["merge", "--abort"]);
    let _ = run_git(repo, &args, MAX_STDOUT_BYTES);
}

pub fn remove_worktree(repo: &Path, path: &Path, force: bool) -> Result<(), String> {
    let mut args: Vec<OsString> = strings_to_args(&["worktree", "remove"]);
    if force {
        args.push(OsString::from("--force"));
    }
    args.push(path.as_os_str().to_owned());
    git_stdout(repo, &args)?;
    Ok(())
}

pub fn head_sha(repo: &Path) -> Result<String, String> {
    let text = git_stdout(repo, &strings_to_args(&["rev-parse", "HEAD"]))?;
    let sha = text.trim().to_string();
    if sha.is_empty() {
        return Err("`git rev-parse HEAD` produced no output".to_string());
    }
    Ok(sha)
}

pub fn current_branch(repo: &Path) -> Result<Option<String>, String> {
    let args = strings_to_args(&["symbolic-ref", "--short", "-q", "HEAD"]);
    let out = run_git(repo, &args, MAX_STDOUT_BYTES)?;
    if out.success {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok(if name.is_empty() { None } else { Some(name) });
    }
    // Detached HEAD: symbolic-ref -q exits 1 with empty stderr.
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.trim().is_empty() {
        Ok(None)
    } else {
        Err(error_from_output(&out, &args))
    }
}

pub fn top_level(path: &Path) -> Result<PathBuf, String> {
    let text = git_stdout(path, &strings_to_args(&["rev-parse", "--show-toplevel"]))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("`git rev-parse --show-toplevel` produced no output".to_string());
    }
    Ok(PathBuf::from(trimmed))
}

/// Resolves the primary repository root even when `path` is inside a linked git worktree.
/// Unlike `top_level` (which returns the worktree directory itself), this resolves
/// `--git-common-dir` so callers can safely run `git worktree remove` or `git branch -D`
/// from outside the linked worktree directory (required on Windows where deleting a
/// process's own CWD fails).
pub fn common_repo_root(path: &Path) -> Result<PathBuf, String> {
    let text = git_stdout(path, &strings_to_args(&["rev-parse", "--git-common-dir"]))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return top_level(path);
    }
    let common = PathBuf::from(trimmed);
    let resolved = if common.is_absolute() {
        common
    } else {
        path.join(common)
    };
    let canonical = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    if canonical
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(".git"))
        && let Some(parent) = canonical.parent()
    {
        return Ok(parent.to_path_buf());
    }
    top_level(path)
}

pub fn status_porcelain(repo: &Path) -> Result<Vec<String>, String> {
    let text = git_stdout(repo, &strings_to_args(&["status", "--porcelain"]))?;
    Ok(text.lines().map(|l| l.to_string()).collect())
}

/// Fast tracked-only porcelain status (`--untracked-files=no`), avoiding multi-second scans
/// across large monorepos containing thousands of untracked build artifacts.
pub fn status_porcelain_tracked(repo: &Path) -> Result<Vec<String>, String> {
    let text = git_stdout(
        repo,
        &strings_to_args(&["status", "--porcelain", "--untracked-files=no"]),
    )?;
    Ok(text.lines().map(|l| l.to_string()).collect())
}

pub fn untracked_files(repo: &Path) -> Result<Vec<String>, String> {
    Ok(status_porcelain(repo)?
        .iter()
        .filter_map(|line| {
            line.strip_prefix("?? ")
                .or_else(|| line.strip_prefix("??"))
                .map(|p| p.to_string())
        })
        .collect())
}

pub fn diff_text(repo: &Path, base: Option<&str>) -> Result<String, String> {
    let args = match base {
        Some(base) => {
            validate_ref_arg(base, "base")?;
            strings_to_args(&["diff", base])
        }
        None => strings_to_args(&["diff", "HEAD"]),
    };
    // Capture one byte past the cap so the reader flags truncation.
    let (text, reader_truncated) = git_stdout_capped(repo, &args, MAX_DIFF_BYTES + 1)?;
    if !reader_truncated && text.len() <= MAX_DIFF_BYTES {
        return Ok(text);
    }
    let mut cut = MAX_DIFF_BYTES.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = text[..cut].to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("[... truncated: diff exceeded 512 KiB ...]\n");
    Ok(out)
}

/// Stage every change in `repo` (`git add -A`, S5 keep-changes).
pub fn add_all(repo: &Path) -> Result<(), String> {
    git_stdout(repo, &strings_to_args(&["add", "-A"]))?;
    Ok(())
}

/// Commit staged changes in `repo` with `message` (`git commit -m`, S5).
/// A clean tree fails with the sentinel error `"nothing to commit"` so
/// callers can map it to layman text without string-matching git output
/// at every layer.
pub fn commit(repo: &Path, message: &str) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("commit message must not be empty".to_string());
    }
    let args = vec![
        OsString::from("commit"),
        OsString::from("-m"),
        OsString::from(message),
    ];
    let out = run_git(repo, &args, MAX_STDOUT_BYTES)?;
    if out.success {
        return Ok(());
    }
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if combined.contains("nothing to commit") {
        return Err("nothing to commit".to_string());
    }
    Err(error_from_output(&out, &args))
}

/// Whether a `status --porcelain` line names only Gestu's own
/// dispatch worktrees (`.gestu-worktrees/…`). Those are job copies
/// Gestu itself created under the project root; counting them would
/// make every project with a finished job permanently "dirty" and
/// block the Keep ff-merge forever.
fn is_gestu_worktree_status_line(line: &str) -> bool {
    let path = line.get(3..).unwrap_or(line).trim().trim_matches('"');
    path == ".gestu-worktrees" || path.starts_with(".gestu-worktrees/")
}

/// Whether `repo` has any uncommitted changes (staged, unstaged, or
/// untracked), via `status --porcelain` (S24 keep-changes merge gate).
/// Untracked dispatch worktrees under `.gestu-worktrees/` do not
/// count (see `is_gestu_worktree_status_line`).
pub fn is_dirty(repo: &Path) -> Result<bool, String> {
    Ok(status_porcelain(repo)?
        .iter()
        .any(|l| !is_gestu_worktree_status_line(l)))
}

/// Fast-forward `repo`'s current branch to `branch`
/// (`git merge --ff-only <branch>`, S24 keep-changes). Succeeds only
/// when `branch` is a strict descendant of HEAD; a diverged branch
/// fails and leaves HEAD untouched. Raw git stderr is returned at this
/// layer — callers map it to layman text.
pub fn merge_ff_only(repo: &Path, branch: &str) -> Result<(), String> {
    validate_ref_arg(branch, "branch")?;
    let args = strings_to_args(&["merge", "--ff-only", branch]);
    let out = run_git(repo, &args, MAX_STDOUT_BYTES)?;
    if out.success {
        Ok(())
    } else {
        Err(error_from_output(&out, &args))
    }
}

/// Discard every uncommitted change in `repo` (S5 undo): unstages and
/// restores tracked files (`git restore --staged --worktree .`), then
/// deletes untracked files/directories (`git clean -fd`; ignored files
/// are kept). Committed history is untouched.
pub fn restore_worktree(repo: &Path) -> Result<(), String> {
    git_stdout(
        repo,
        &strings_to_args(&["restore", "--staged", "--worktree", "."]),
    )?;
    git_stdout(repo, &strings_to_args(&["clean", "-fd"]))?;
    Ok(())
}

/// Push `branch` (default: current branch) to `remote` (default
/// `origin`) with upstream tracking (`git push -u`, S13).
pub fn push(repo: &Path, remote: Option<&str>, branch: Option<&str>) -> Result<(), String> {
    let remote = remote.unwrap_or("origin");
    validate_ref_arg(remote, "remote")?;
    let branch_owned;
    let branch: &str = match branch {
        Some(b) => b,
        None => {
            branch_owned = current_branch(repo)?
                .ok_or_else(|| "detached HEAD: no branch to push".to_string())?;
            &branch_owned
        }
    };
    validate_ref_arg(branch, "branch")?;
    let args = vec![
        OsString::from("push"),
        OsString::from("-u"),
        OsString::from(remote),
        OsString::from(branch),
    ];
    let out = run_git(repo, &args, MAX_STDOUT_BYTES)?;
    if out.success {
        Ok(())
    } else {
        Err(error_from_output(&out, &args))
    }
}

/// Create a pull request for the current (already-pushed) branch via
/// the GitHub CLI (`gh pr create`, S13). Returns the PR URL parsed
/// from gh's stdout.
pub fn create_pr(repo: &Path, title: &str, body: &str) -> Result<String, String> {
    if title.trim().is_empty() {
        return Err("pull request title must not be empty".to_string());
    }
    let args = vec![
        OsString::from("pr"),
        OsString::from("create"),
        OsString::from("--title"),
        OsString::from(title),
        OsString::from("--body"),
        OsString::from(body),
    ];
    let out = run_program("gh", repo, &args, MAX_STDOUT_BYTES)?;
    if !out.success {
        return Err(error_from_output(&out, &args));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("https://") {
            return Ok(line.to_string());
        }
    }
    Err("gh did not return a pull request URL".to_string())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::*;

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn tempfile_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_git_ok(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn git {args:?} in {}: {e}", cwd.display()));
        assert!(
            out.status.success(),
            "git {args:?} failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Returns (base, repo): repo is `<base>/repo` with one committed file.
    fn make_repo(prefix: &str) -> (PathBuf, PathBuf) {
        let base = tempfile_dir(prefix);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["config", "user.email", "gestu-test@example.com"]);
        run_git_ok(&repo, &["config", "user.name", "Gestu Test"]);
        run_git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        run_git_ok(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("hello.txt"), "line1\nline2\n").unwrap();
        run_git_ok(&repo, &["add", "hello.txt"]);
        run_git_ok(&repo, &["commit", "-m", "init"]);
        (base, repo)
    }

    fn cleanup(base: &Path) {
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn create_worktree_checks_out_branch_and_isolates_files() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_create_wt");
        // Nested path: parent does not exist yet and must be created.
        let wt_path = base.join("nested").join("wt-feature");

        let wt = create_worktree(&repo, &wt_path, "feature/test", None).expect("create worktree");
        assert_eq!(wt.path, wt_path);
        assert_eq!(wt.branch, "feature/test");
        assert_eq!(wt.head_sha, head_sha(&repo).unwrap());
        assert!(wt_path.join("hello.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(wt_path.join("hello.txt")).unwrap(),
            "line1\nline2\n"
        );
        assert_eq!(
            current_branch(&wt_path).unwrap().as_deref(),
            Some("feature/test")
        );

        // Editing the worktree copy must not touch the main checkout.
        std::fs::write(wt_path.join("hello.txt"), "line1\nWORKTREE_EDIT\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "line1\nline2\n",
            "main repo file must be untouched by worktree edits"
        );

        // Existing branch must fail cleanly (no -B force).
        let dup_path = base.join("wt-duplicate");
        let dup_err = create_worktree(&repo, &dup_path, "feature/test", None)
            .expect_err("duplicate branch must fail");
        assert!(
            dup_err.contains("already exists") || dup_err.contains("feature/test"),
            "unexpected duplicate-branch error: {dup_err}"
        );

        // Restore clean state, then a plain remove succeeds.
        std::fs::write(wt_path.join("hello.txt"), "line1\nline2\n").unwrap();
        remove_worktree(&repo, &wt_path, false).expect("remove clean worktree");
        assert!(!wt_path.exists());

        cleanup(&base);
    }

    #[test]
    fn list_worktrees_shows_main_and_created() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_list_wt");
        let wt_path = base.join("wt-listed");
        create_worktree(&repo, &wt_path, "feature/list", None).expect("create worktree");

        let list = list_worktrees(&repo).expect("list worktrees");
        assert_eq!(list.len(), 2, "expected main + created, got {list:?}");

        let main = list
            .iter()
            .find(|w| w.path.file_name().map(|n| n == "repo").unwrap_or(false))
            .expect("main worktree in list");
        assert_eq!(main.branch, "main");
        assert_eq!(main.head_sha, head_sha(&repo).unwrap());

        let created = list
            .iter()
            .find(|w| {
                w.path
                    .file_name()
                    .map(|n| n == "wt-listed")
                    .unwrap_or(false)
            })
            .expect("created worktree in list");
        assert_eq!(created.branch, "feature/list");
        assert_eq!(created.head_sha, main.head_sha);

        remove_worktree(&repo, &wt_path, false).expect("cleanup worktree");
        cleanup(&base);
    }

    #[test]
    fn remove_worktree_dirty_requires_force() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_remove_wt");
        let wt_path = base.join("wt-dirty");
        create_worktree(&repo, &wt_path, "feature/dirty", None).expect("create worktree");

        std::fs::write(wt_path.join("hello.txt"), "dirty\n").unwrap();
        let err = remove_worktree(&repo, &wt_path, false)
            .expect_err("removing a dirty worktree without force must fail");
        assert!(!err.is_empty(), "error must carry trimmed git stderr");
        assert!(
            wt_path.exists(),
            "failed removal must leave worktree in place"
        );

        remove_worktree(&repo, &wt_path, true).expect("force remove dirty worktree");
        assert!(!wt_path.exists());

        cleanup(&base);
    }

    #[test]
    fn gestu_worktree_status_lines_are_recognized() {
        assert!(is_gestu_worktree_status_line(
            "?? .gestu-worktrees/abc1234/task-id/phone-pm-test.txt"
        ));
        assert!(is_gestu_worktree_status_line("?? .gestu-worktrees/"));
        // Real user changes still count as dirty.
        assert!(!is_gestu_worktree_status_line("?? phone-pm-test.txt"));
        assert!(!is_gestu_worktree_status_line(
            " M crates/gestu-app/src/state.rs"
        ));
        assert!(!is_gestu_worktree_status_line(
            "?? .gestu-worktrees-backup/file.txt"
        ));
    }

    #[test]
    fn status_porcelain_and_untracked_reflect_changes() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_status");

        assert!(
            status_porcelain(&repo).unwrap().is_empty(),
            "fresh repo is clean"
        );
        assert!(untracked_files(&repo).unwrap().is_empty());

        std::fs::write(repo.join("hello.txt"), "line1\nMODIFIED\n").unwrap();
        std::fs::write(repo.join("untracked.txt"), "new\n").unwrap();

        let status = status_porcelain(&repo).unwrap();
        assert!(
            status.iter().any(|l| l == " M hello.txt"),
            "expected modified line, got {status:?}"
        );
        assert!(
            status.iter().any(|l| l == "?? untracked.txt"),
            "expected untracked line, got {status:?}"
        );
        assert_eq!(
            untracked_files(&repo).unwrap(),
            vec!["untracked.txt".to_string()]
        );

        cleanup(&base);
    }

    #[test]
    fn diff_text_none_and_against_base_sha() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_diff");
        let base_sha = head_sha(&repo).unwrap();

        std::fs::write(repo.join("hello.txt"), "line1\nline2 CHANGED\nline3\n").unwrap();

        let vs_head = diff_text(&repo, None).unwrap();
        assert!(
            vs_head.contains("+line2 CHANGED"),
            "diff vs HEAD: {vs_head}"
        );
        assert!(vs_head.contains("-line2"), "diff vs HEAD: {vs_head}");

        // Unstaged worktree-vs-base must also show the change.
        let vs_base = diff_text(&repo, Some(&base_sha)).unwrap();
        assert!(
            vs_base.contains("+line2 CHANGED"),
            "diff vs base: {vs_base}"
        );

        // After committing, vs HEAD is clean but vs base still shows it.
        run_git_ok(&repo, &["add", "hello.txt"]);
        run_git_ok(&repo, &["commit", "-m", "change line2"]);
        assert!(diff_text(&repo, None).unwrap().trim().is_empty());
        let vs_base_after = diff_text(&repo, Some(&base_sha)).unwrap();
        assert!(
            vs_base_after.contains("+line2 CHANGED"),
            "post-commit diff vs base: {vs_base_after}"
        );

        cleanup(&base);
    }

    #[test]
    fn head_branch_top_level_and_non_repo() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_sanity");

        let sha = head_sha(&repo).unwrap();
        assert_eq!(sha.len(), 40, "expected full SHA-1, got {sha}");
        assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));

        assert_eq!(current_branch(&repo).unwrap().as_deref(), Some("main"));

        let top = top_level(&repo).unwrap();
        assert!(
            top.ends_with("repo"),
            "top_level should end with repo dir, got {}",
            top.display()
        );
        // Subdirectory resolves to the same top level.
        let sub = repo.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(top_level(&sub).unwrap(), top);

        // Non-repo dir fails cleanly.
        let plain = base.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(head_sha(&plain).is_err());
        assert!(top_level(&plain).is_err());
        assert!(status_porcelain(&plain).is_err());
        assert!(current_branch(&plain).is_err());

        // Branch validation.
        assert!(create_worktree(&repo, &base.join("wt-bad"), "bad branch", None).is_err());
        assert!(create_worktree(&repo, &base.join("wt-bad"), "", None).is_err());

        cleanup(&base);
    }

    #[test]
    fn add_all_commit_round_trip_and_nothing_to_commit() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_add_commit");

        // Clean tree: commit reports the sentinel.
        assert_eq!(
            commit(&repo, "Gestu: nothing").unwrap_err(),
            "nothing to commit"
        );
        assert!(commit(&repo, "  ").is_err(), "blank message rejected");

        std::fs::write(repo.join("hello.txt"), "line1\nKEPT\n").unwrap();
        std::fs::write(repo.join("new.txt"), "fresh\n").unwrap();
        add_all(&repo).expect("git add -A");
        commit(&repo, "Gestu: keep this").expect("commit staged changes");
        assert!(
            status_porcelain(&repo).unwrap().is_empty(),
            "tree clean after add+commit"
        );
        assert_eq!(
            run_git_ok(&repo, &["log", "-1", "--format=%s"]),
            "Gestu: keep this"
        );
        // Diff against the pre-change commit still shows the kept work.
        let parent = run_git_ok(&repo, &["rev-parse", "HEAD~1"]);
        assert!(diff_text(&repo, Some(&parent)).unwrap().contains("+KEPT"));

        cleanup(&base);
    }

    #[test]
    fn push_to_bare_remote_sets_upstream_and_branch() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_push");
        let bare = base.join("remote.git");
        run_git_ok(&base, &["init", "--bare", &bare.to_string_lossy()]);
        run_git_ok(&repo, &["remote", "add", "origin", &bare.to_string_lossy()]);
        push(&repo, None, None).expect("push current branch");
        assert!(run_git_ok(&bare, &["rev-parse", "--verify", "refs/heads/main"]).len() >= 7);
        // Second commit pushes as an update.
        std::fs::write(repo.join("hello.txt"), "line1\nline2\nline3\n").unwrap();
        run_git_ok(&repo, &["add", "hello.txt"]);
        run_git_ok(&repo, &["commit", "-m", "more"]);
        push(&repo, Some("origin"), Some("main")).expect("push update");
        assert_eq!(
            run_git_ok(&bare, &["rev-parse", "main"]),
            head_sha(&repo).unwrap()
        );
        // Invalid branch names are rejected before spawning git.
        assert!(push(&repo, None, Some("-bad")).is_err());
        cleanup(&base);
    }

    #[test]
    fn create_pr_validates_title() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_pr_valid");
        assert!(create_pr(&repo, "  ", "body").is_err());
        // No GitHub remote (and usually no gh at all): must error, never Ok.
        assert!(create_pr(&repo, "title", "body").is_err());
        cleanup(&base);
    }

    #[test]
    fn restore_worktree_discards_modification_and_untracked() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_restore");

        std::fs::write(repo.join("hello.txt"), "line1\nDISCARD\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "temp\n").unwrap();
        std::fs::create_dir_all(repo.join("scratch-dir")).unwrap();
        std::fs::write(repo.join("scratch-dir/nested.txt"), "temp\n").unwrap();
        add_all(&repo).expect("stage everything");
        std::fs::write(repo.join("hello.txt"), "line1\nDISCARD2\n").unwrap();

        restore_worktree(&repo).expect("restore worktree");
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "line1\nline2\n",
            "tracked modification discarded"
        );
        assert!(!repo.join("scratch.txt").exists(), "untracked removed");
        assert!(
            !repo.join("scratch-dir").exists(),
            "untracked directory removed"
        );
        assert!(
            status_porcelain(&repo).unwrap().is_empty(),
            "tree clean after restore"
        );

        cleanup(&base);
    }

    #[test]
    fn add_commit_restore_error_on_non_repo() {
        if !git_available() {
            return;
        }
        let base = tempfile_dir("git_nonrepo_helpers");
        let plain = base.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(add_all(&plain).is_err());
        assert!(commit(&plain, "x").is_err());
        assert!(restore_worktree(&plain).is_err());
        cleanup(&base);
    }

    #[test]
    fn merge_ff_only_updates_original_head() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_merge_ff");
        let wt_path = base.join("wt-merge-ff");
        create_worktree(&repo, &wt_path, "gestu/job", None).expect("create worktree");

        // Extra commit on the job branch (via its worktree).
        std::fs::write(wt_path.join("hello.txt"), "line1\nJOB_EDIT\n").unwrap();
        add_all(&wt_path).expect("stage job change");
        commit(&wt_path, "Gestu: job edit").expect("commit job change");
        assert!(
            !is_dirty(&wt_path).unwrap(),
            "job worktree clean after commit"
        );
        let branch_head = head_sha(&wt_path).unwrap();
        assert_ne!(head_sha(&repo).unwrap(), branch_head, "main not yet moved");
        assert!(!is_dirty(&repo).unwrap(), "original clean before merge");
        std::fs::write(repo.join("scratch.txt"), "dirty\n").unwrap();
        assert!(is_dirty(&repo).unwrap(), "dirty original detected");
        std::fs::remove_file(repo.join("scratch.txt")).unwrap();

        merge_ff_only(&repo, "gestu/job").expect("ff-only merge into original");
        assert_eq!(
            head_sha(&repo).unwrap(),
            branch_head,
            "original HEAD fast-forwarded"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "line1\nJOB_EDIT\n",
            "original folder now carries the job change"
        );

        remove_worktree(&repo, &wt_path, false).expect("cleanup worktree");
        cleanup(&base);
    }

    #[test]
    fn merge_ff_only_diverged_branch_errors_and_head_unchanged() {
        if !git_available() {
            return;
        }
        let (base, repo) = make_repo("git_merge_diverged");
        let wt_path = base.join("wt-merge-diverged");
        create_worktree(&repo, &wt_path, "gestu/diverged", None).expect("create worktree");
        std::fs::write(wt_path.join("hello.txt"), "line1\nJOB_EDIT\n").unwrap();
        add_all(&wt_path).expect("stage job change");
        commit(&wt_path, "Gestu: job edit").expect("commit job change");

        // Original moves on independently, so the branches diverge.
        std::fs::write(repo.join("hello.txt"), "line1\nMAIN_EDIT\n").unwrap();
        run_git_ok(&repo, &["add", "hello.txt"]);
        run_git_ok(&repo, &["commit", "-m", "main moves on"]);
        let head_before = head_sha(&repo).unwrap();

        let err = merge_ff_only(&repo, "gestu/diverged")
            .expect_err("diverged branch must not fast-forward");
        assert!(!err.is_empty(), "merge failure carries git stderr");
        assert_eq!(
            head_sha(&repo).unwrap(),
            head_before,
            "HEAD unchanged on failure"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "line1\nMAIN_EDIT\n",
            "original file untouched by failed merge"
        );

        remove_worktree(&repo, &wt_path, false).expect("cleanup worktree");
        cleanup(&base);
    }

    #[test]
    fn merge_ff_only_rejects_invalid_branch_name() {
        // Validation must fire before any git spawn: even a non-repo
        // path yields the validation error, not a spawn/git failure.
        let base = tempfile_dir("git_merge_invalid");
        let plain = base.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let err = merge_ff_only(&plain, "-x").expect_err("invalid branch must be rejected");
        assert!(
            err.contains("must not start with '-'"),
            "validation error expected before spawn, got: {err}"
        );
        cleanup(&base);
    }

    #[test]
    fn parse_worktree_list_handles_detached_head() {
        let text = "worktree C:/tmp/repo\nHEAD 0123456789abcdef0123456789abcdef01234567\nbranch refs/heads/main\n\nworktree C:/tmp/wt-detached\nHEAD abcdef0123456789abcdef0123456789abcdef01\ndetached\n";
        let parsed = parse_worktree_list(&text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].branch, "main");
        assert_eq!(parsed[0].head_sha.len(), 40);
        assert_eq!(
            parsed[1].branch, "abcdef0",
            "detached branch is the short SHA"
        );
        assert_eq!(parsed[1].path, PathBuf::from("C:/tmp/wt-detached"));
    }

    #[test]
    fn push_rejects_flag_injection_before_spawning_git() {
        let base = tempfile_dir("git_push_invalid");
        let plain = base.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let err_remote = push(&plain, Some("--upload-pack=evil"), Some("main"))
            .expect_err("flag-like remote must be rejected");
        assert!(
            err_remote.contains("must not start with '-'"),
            "remote validation must fire before spawn, got: {err_remote}"
        );
        let err_branch = push(&plain, Some("origin"), Some("-bad-branch"))
            .expect_err("flag-like branch must be rejected");
        assert!(
            err_branch.contains("must not start with '-'"),
            "branch validation must fire before spawn, got: {err_branch}"
        );
        cleanup(&base);
    }
}
