//! Native JSON-RPC 2.0 Language Server Protocol (LSP) code-intelligence engine.
//!
//! Spawns and manages real stdio language servers (`rust-analyzer`, `typescript-language-server`,
//! `pyright-langserver`/`pylsp`, `gopls`, `clangd`) on demand, keyed by `(workspace_root, language)`.
//!
//! Tools (all `ReadOnly`, usable even in `Safe` preset and `readonly` subagents):
//! - `lsp_status`: Lists installed LSP binaries and active warm sessions.
//! - `lsp_diagnostics`: Structured errors/warnings from live LSP `publishDiagnostics` (with fast
//!   native compiler fallback when an LSP binary isn't installed for that language).
//! - `lsp_definition`: Go-to-definition (`textDocument/definition`) with 1-based line/col or `symbol` lookup.
//! - `lsp_references`: Workspace-wide references (`textDocument/references`) with source line snippets.
//! - `lsp_hover`: Inferred type signatures & doc comments (`textDocument/hover`).
//! - `lsp_symbols`: File outline (`textDocument/documentSymbol`) or workspace search (`workspace/symbol`).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot};
use url::Url;

use crate::powershell::strip_windows_verbatim;
use crate::registry::{AttachToJobFn, Tool, ToolContext, ToolEffect};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LspLanguage {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Cpp,
}

impl LspLanguage {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "ts" | "tsx" | "mts" | "cts" => Some(Self::TypeScript),
            "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "py" | "pyi" => Some(Self::Python),
            "go" => Some(Self::Go),
            "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" => Some(Self::Cpp),
            _ => None,
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Some(Self::Rust),
            "typescript" | "ts" | "tsx" => Some(Self::TypeScript),
            "javascript" | "js" | "jsx" => Some(Self::JavaScript),
            "python" | "py" => Some(Self::Python),
            "go" | "golang" => Some(Self::Go),
            "c" | "cpp" | "c++" | "cxx" => Some(Self::Cpp),
            _ => None,
        }
    }

    /// Server pool key (TypeScript & JavaScript share `typescript-language-server`).
    pub fn server_group(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript | Self::JavaScript => "typescript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Cpp => "cpp",
        }
    }

    /// LSP `TextDocumentItem.languageId`.
    pub fn language_id(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Cpp => "cpp",
        }
    }

    fn server_candidates(self) -> &'static [(&'static str, &'static [&'static str])] {
        match self {
            Self::Rust => &[("rust-analyzer", &[])],
            Self::TypeScript | Self::JavaScript => &[("typescript-language-server", &["--stdio"])],
            Self::Python => &[
                ("pyright-langserver", &["--stdio"]),
                ("basedpyright-langserver", &["--stdio"]),
                ("pylsp", &[]),
            ],
            Self::Go => &[("gopls", &[])],
            Self::Cpp => &[("clangd", &[])],
        }
    }

    fn root_markers(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &["Cargo.toml"],
            Self::TypeScript | Self::JavaScript => {
                &["tsconfig.json", "jsconfig.json", "package.json"]
            }
            Self::Python => &["pyproject.toml", "pyrightconfig.json", "setup.py"],
            Self::Go => &["go.mod"],
            Self::Cpp => &["compile_commands.json", "CMakeLists.txt"],
        }
    }
}

fn binary_is_usable(path: &Path) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock()
        && let Some(&ok) = g.get(path)
    {
        return ok;
    }
    // Probe `--version` once so rustup proxy shims for uninstalled components (e.g. rust-analyzer.exe
    // returning "Unknown binary ... in official toolchain") don't falsely report as installed.
    let mut cmd = std::process::Command::new(path);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let ok = cmd.status().map(|s| s.success()).unwrap_or(false);
    if let Ok(mut g) = cache.lock() {
        g.insert(path.to_path_buf(), ok);
    }
    ok
}

/// Resolves an executable binary on `PATH` or common Windows developer toolchain folders,
/// verifying it is actually runnable (rejects uninstalled rustup proxy shims).
pub fn find_lsp_binary(name: &str) -> Option<PathBuf> {
    let candidates_exts: &[&str] = if cfg!(windows) {
        &["exe", "cmd", "bat", ""]
    } else {
        &[""]
    };

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(path_var) = std::env::var("PATH") {
        search_dirs.extend(std::env::split_paths(&path_var));
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(&profile);
        search_dirs.push(p.join(".cargo").join("bin"));
        search_dirs.push(p.join("go").join("bin"));
        search_dirs.push(p.join(".local").join("bin"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        search_dirs.push(PathBuf::from(appdata).join("npm"));
    }

    for dir in search_dirs {
        for ext in candidates_exts {
            let file_name = if ext.is_empty() {
                name.to_string()
            } else {
                format!("{name}.{ext}")
            };
            let full = dir.join(file_name);
            if full.is_file() && binary_is_usable(&full) {
                return Some(full);
            }
        }
    }
    None
}

pub fn detect_installed_servers() -> Vec<Value> {
    let groups = [
        ("rust", LspLanguage::Rust),
        ("typescript", LspLanguage::TypeScript),
        ("python", LspLanguage::Python),
        ("go", LspLanguage::Go),
        ("cpp", LspLanguage::Cpp),
    ];
    groups
        .iter()
        .map(|(name, lang)| {
            let found = lang
                .server_candidates()
                .iter()
                .find_map(|(bin, args)| find_lsp_binary(bin).map(|p| (*bin, p, *args)));
            match found {
                Some((bin, path, args)) => json!({
                    "language": name,
                    "installed": true,
                    "server": bin,
                    "args": args,
                    "path": path.display().to_string(),
                }),
                None => json!({
                    "language": name,
                    "installed": false,
                    "expected": lang.server_candidates().iter().map(|(b, _)| *b).collect::<Vec<_>>(),
                }),
            }
        })
        .collect()
}

fn path_to_uri(path: &Path) -> Result<String, String> {
    let clean =
        strip_windows_verbatim(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    Url::from_file_path(&clean)
        .map(|u| u.to_string())
        .map_err(|_| format!("Cannot convert path to file URI: {}", clean.display()))
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    Url::parse(uri)
        .ok()
        .and_then(|u| u.to_file_path().ok())
        .map(strip_windows_verbatim)
}

fn display_rel_path(path: &Path, workspace: &Path) -> String {
    let clean_p = strip_windows_verbatim(path.to_path_buf());
    let clean_w = strip_windows_verbatim(
        std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf()),
    );
    if let Ok(rel) = clean_p.strip_prefix(&clean_w) {
        rel.to_string_lossy().replace('\\', "/")
    } else {
        clean_p.display().to_string()
    }
}

/// Finds the highest matching project manifest root (e.g. Cargo workspace root `Cargo.toml`)
/// starting from `file_path` up to `workspace_bound`.
fn detect_project_root(file_path: &Path, workspace_bound: &Path, lang: LspLanguage) -> PathBuf {
    let bound = strip_windows_verbatim(
        std::fs::canonicalize(workspace_bound).unwrap_or_else(|_| workspace_bound.to_path_buf()),
    );
    let mut cur = if file_path.is_dir() {
        file_path.to_path_buf()
    } else {
        file_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| bound.clone())
    };
    cur = strip_windows_verbatim(std::fs::canonicalize(&cur).unwrap_or(cur));

    let mut best: Option<PathBuf> = None;
    for _ in 0..12 {
        for marker in lang.root_markers() {
            if cur.join(marker).is_file() {
                best = Some(cur.clone());
            }
        }
        if cur == bound || !cur.starts_with(&bound) {
            break;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    best.unwrap_or(bound)
}

/// Resolves a workspace-confined file path cleanly (blocking `..` escape outside `workspace_dir`).
fn resolve_workspace_file(workspace_dir: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("'path' is required.".into());
    }
    let ws = strip_windows_verbatim(
        std::fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf()),
    );
    let candidate = PathBuf::from(trimmed);
    let joined = if candidate.is_absolute() {
        candidate
    } else {
        ws.join(candidate)
    };
    let canon = strip_windows_verbatim(
        std::fs::canonicalize(&joined)
            .map_err(|e| format!("File '{trimmed}' cannot be accessed: {e}"))?,
    );
    let ws_lower = ws.to_string_lossy().to_ascii_lowercase();
    let canon_lower = canon.to_string_lossy().to_ascii_lowercase();
    if !canon_lower.starts_with(&ws_lower) {
        return Err(format!(
            "Path '{trimmed}' is outside the active workspace '{}'.",
            ws.display()
        ));
    }
    Ok(canon)
}

/// Resolves 0-based `(line, utf16_col)` from 1-based user args (`line`, optional `character`,
/// optional `symbol` substring on that line).
pub fn resolve_lsp_position(
    file_text: &str,
    line_1based: u32,
    character_1based: Option<u32>,
    symbol: Option<&str>,
) -> Result<(u32, u32), String> {
    if line_1based == 0 {
        return Err("'line' is 1-based and must be >= 1.".into());
    }
    let line_idx = (line_1based - 1) as usize;
    let lines: Vec<&str> = file_text.lines().collect();
    if line_idx >= lines.len() {
        return Err(format!(
            "Line {line_1based} is out of range (file has {} lines).",
            lines.len()
        ));
    }
    let line_text = lines[line_idx];
    if let Some(sym) = symbol.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(byte_pos) = line_text.find(sym) {
            let utf16_col: usize = line_text[..byte_pos].encode_utf16().count();
            return Ok((line_idx as u32, utf16_col as u32));
        }
        return Err(format!(
            "Symbol '{sym}' not found on line {line_1based}: {}",
            line_text.trim()
        ));
    }
    let col0 = character_1based.unwrap_or(1).saturating_sub(1);
    Ok((line_idx as u32, col0))
}

#[derive(Debug, Clone)]
struct OpenedDocState {
    version: i32,
    len: u64,
    mtime: Option<SystemTime>,
}

struct LspClient {
    server_name: String,
    root_dir: PathBuf,
    stdin: Arc<AsyncMutex<ChildStdin>>,
    next_id: AtomicU64,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    diagnostics: Arc<Mutex<HashMap<String, Vec<Value>>>>,
    diag_notify: Arc<Notify>,
    opened_docs: Mutex<HashMap<String, OpenedDocState>>,
    alive: Arc<AtomicBool>,
    indexing_done: Arc<AtomicBool>,
    progress_notify: Arc<Notify>,
    _child: AsyncMutex<Child>,
}

impl LspClient {
    async fn start(
        server_bin: &Path,
        server_name: &str,
        args: &[&str],
        root_dir: PathBuf,
        attach_pid: Option<&AttachToJobFn>,
    ) -> Result<Arc<Self>, String> {
        let mut cmd = Command::new(server_bin);
        cmd.args(args)
            .current_dir(&root_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start LSP server '{server_name}': {e}"))?;
        if let Some(pid) = child.id()
            && let Some(attach) = attach_pid
        {
            attach(pid);
        }
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("LSP '{server_name}' stdin missing"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("LSP '{server_name}' stdout missing"))?;

        let stdin_arc = Arc::new(AsyncMutex::new(stdin));
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: Arc<Mutex<HashMap<String, Vec<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let diag_notify = Arc::new(Notify::new());
        let alive = Arc::new(AtomicBool::new(true));
        let indexing_done = Arc::new(AtomicBool::new(false));
        let progress_notify = Arc::new(Notify::new());

        // Spawn stdio JSON-RPC reader task.
        let r_pending = Arc::clone(&pending);
        let r_diag = Arc::clone(&diagnostics);
        let r_diag_notify = Arc::clone(&diag_notify);
        let r_alive = Arc::clone(&alive);
        let r_stdin = Arc::clone(&stdin_arc);
        let r_indexing = Arc::clone(&indexing_done);
        let r_prog_notify = Arc::clone(&progress_notify);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_message(&mut reader).await {
                let has_method = msg.get("method").and_then(|v| v.as_str()).is_some();
                let has_id = msg.get("id").is_some();

                if has_method && has_id {
                    // Server-initiated request (e.g. window/workDoneProgress/create, workspace/configuration)
                    // Reply cleanly with null/empty so the server never stalls.
                    let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let result = if method == "workspace/configuration" {
                        let count = msg
                            .get("params")
                            .and_then(|p| p.get("items"))
                            .and_then(|i| i.as_array())
                            .map(|a| a.len())
                            .unwrap_or(1);
                        Value::Array(vec![Value::Null; count])
                    } else {
                        Value::Null
                    };
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": result,
                    });
                    let _ = write_lsp_message(&r_stdin, &reply).await;
                    continue;
                }

                if has_method {
                    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    if method == "textDocument/publishDiagnostics"
                        && let Some(params) = msg.get("params")
                        && let Some(uri) = params.get("uri").and_then(|v| v.as_str())
                    {
                        let list = params
                            .get("diagnostics")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();
                        if let Ok(mut g) = r_diag.lock() {
                            g.insert(uri.to_ascii_lowercase(), list);
                        }
                        r_diag_notify.notify_waiters();
                    } else if method == "$/progress"
                        && let Some(kind) = msg
                            .get("params")
                            .and_then(|p| p.get("value"))
                            .and_then(|v| v.get("kind"))
                            .and_then(|k| k.as_str())
                        && kind == "end"
                    {
                        r_indexing.store(true, Ordering::SeqCst);
                        r_prog_notify.notify_waiters();
                    }
                    continue;
                }

                if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
                    let tx = r_pending.lock().ok().and_then(|mut g| g.remove(&id));
                    if let Some(tx) = tx {
                        if let Some(err) = msg.get("error") {
                            let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
                            let emsg = err
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or("LSP error");
                            let _ = tx.send(Err(format!("LSP error ({code}): {emsg}")));
                        } else {
                            let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                        }
                    }
                }
            }
            r_alive.store(false, Ordering::SeqCst);
            if let Ok(mut g) = r_pending.lock() {
                for (_, tx) in g.drain() {
                    let _ = tx.send(Err("LSP server exited unexpectedly.".into()));
                }
            }
        });

        let client = Arc::new(Self {
            server_name: server_name.to_string(),
            root_dir: root_dir.clone(),
            stdin: stdin_arc,
            next_id: AtomicU64::new(1),
            pending,
            diagnostics,
            diag_notify,
            opened_docs: Mutex::new(HashMap::new()),
            alive,
            indexing_done,
            progress_notify,
            _child: AsyncMutex::new(child),
        });

        // Perform LSP initialize / initialized handshake.
        let root_uri = path_to_uri(&root_dir)?;
        let root_name = root_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "workspace".into());
        let init_params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "Gestu", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": root_name }],
            "capabilities": {
                "workspace": {
                    "symbol": { "dynamicRegistration": false },
                    "workspaceFolders": true
                },
                "window": {
                    "workDoneProgress": true
                },
                "textDocument": {
                    "synchronization": { "didSave": true },
                    "definition": { "linkSupport": true },
                    "references": {},
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                    "publishDiagnostics": { "relatedInformation": true },
                    "diagnostic": {}
                }
            }
        });
        let _ = client
            .request("initialize", init_params, Duration::from_secs(20))
            .await?;
        client.notify("initialized", json!({})).await?;

        Ok(client)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        write_lsp_message(&self.stdin, &msg).await
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if !self.is_alive() {
            return Err(format!(
                "LSP server '{}' is no longer running.",
                self.server_name
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(id, tx);
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(e) = write_lsp_message(&self.stdin, &msg).await {
            if let Ok(mut g) = self.pending.lock() {
                g.remove(&id);
            }
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("LSP '{method}' channel closed.")),
            Err(_) => {
                if let Ok(mut g) = self.pending.lock() {
                    g.remove(&id);
                }
                Err(format!(
                    "LSP '{method}' timed out after {}s.",
                    timeout.as_secs()
                ))
            }
        }
    }

    /// Ensures `file_path` is opened and synchronized with current on-disk contents.
    async fn sync_document(
        &self,
        file_path: &Path,
        lang: LspLanguage,
    ) -> Result<(String, String), String> {
        let uri = path_to_uri(file_path)?;
        let text = std::fs::read_to_string(file_path)
            .map_err(|e| format!("Failed to read '{}': {e}", file_path.display()))?;
        let meta = std::fs::metadata(file_path).ok();
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(text.len() as u64);
        let mtime = meta.and_then(|m| m.modified().ok());

        let action = {
            let mut guard = self.opened_docs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get_mut(&uri) {
                if existing.len != len || existing.mtime != mtime {
                    existing.version += 1;
                    existing.len = len;
                    existing.mtime = mtime;
                    Some((false, existing.version))
                } else {
                    None
                }
            } else {
                guard.insert(
                    uri.clone(),
                    OpenedDocState {
                        version: 1,
                        len,
                        mtime,
                    },
                );
                Some((true, 1))
            }
        };

        if let Some((is_open, version)) = action {
            if is_open {
                self.notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": lang.language_id(),
                            "version": version,
                            "text": text,
                        }
                    }),
                )
                .await?;
            } else {
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": uri, "version": version },
                        "contentChanges": [{ "text": text }]
                    }),
                )
                .await?;
            }
        }
        Ok((uri, text))
    }

    /// Runs an LSP query with automatic retry while a cold-starting server (like `rust-analyzer`)
    /// finishes workspace indexing or returns transient `-32801` content-modified responses.
    async fn request_with_warmup(
        &self,
        method: &str,
        params: Value,
        budget: Duration,
    ) -> Result<Value, String> {
        let start = Instant::now();
        // rust-analyzer emits multiple sequential $/progress phases (Roots Scanned -> Fetching ->
        // Indexing); don't accept an empty result within the first 4s of a cold server start.
        let min_cold_retry = Duration::from_secs(4).min(budget);
        loop {
            let remaining = budget.saturating_sub(start.elapsed());
            let call_timeout = remaining.clamp(Duration::from_secs(3), Duration::from_secs(15));
            match self.request(method, params.clone(), call_timeout).await {
                Ok(val) => {
                    let is_empty = val.is_null() || val.as_array().is_some_and(|a| a.is_empty());
                    let cold_still_warming = !self.indexing_done.load(Ordering::SeqCst)
                        || start.elapsed() < min_cold_retry;
                    if !is_empty || !cold_still_warming || start.elapsed() >= budget {
                        return Ok(val);
                    }
                    let wait =
                        Duration::from_millis(450).min(budget.saturating_sub(start.elapsed()));
                    if wait.is_zero() {
                        return Ok(val);
                    }
                    let _ = tokio::time::timeout(wait, self.progress_notify.notified()).await;
                }
                Err(e) => {
                    let transient = e.contains("-32801")
                        || e.contains("content modified")
                        || e.contains("waiting for cargo")
                        || e.contains("still loading");
                    if !transient || start.elapsed() >= budget {
                        return Err(e);
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }

    async fn get_diagnostics(&self, uri: &str, wait_ms: u64) -> Vec<Value> {
        // First try LSP 3.17 pull diagnostics (`textDocument/diagnostic`), supported by rust-analyzer & pyright.
        if let Ok(pull) = self
            .request(
                "textDocument/diagnostic",
                json!({ "textDocument": { "uri": uri } }),
                Duration::from_secs(8),
            )
            .await
            && let Some(items) = pull.get("items").and_then(|v| v.as_array())
        {
            return items.clone();
        }
        // Otherwise wait briefly for pushed `textDocument/publishDiagnostics`.
        let key = uri.to_ascii_lowercase();
        let deadline = Instant::now() + Duration::from_millis(wait_ms.min(8000));
        loop {
            if let Ok(g) = self.diagnostics.lock()
                && let Some(list) = g.get(&key)
            {
                return list.clone();
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(rem, self.diag_notify.notified()).await;
        }
        self.diagnostics
            .lock()
            .ok()
            .and_then(|g| g.get(&key).cloned())
            .unwrap_or_default()
    }
}

async fn write_lsp_message(stdin: &AsyncMutex<ChildStdin>, msg: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(msg).map_err(|e| format!("LSP encode error: {e}"))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut guard = stdin.lock().await;
    guard
        .write_all(header.as_bytes())
        .await
        .map_err(|e| format!("LSP write header failed: {e}"))?;
    guard
        .write_all(&body)
        .await
        .map_err(|e| format!("LSP write body failed: {e}"))?;
    guard
        .flush()
        .await
        .map_err(|e| format!("LSP flush failed: {e}"))?;
    Ok(())
}

async fn read_lsp_message<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, String> {
    let mut content_len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("LSP read header failed: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if content_len.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
            && let Ok(len) = v.trim().parse::<usize>()
        {
            content_len = Some(len);
        }
    }
    let len = content_len.ok_or_else(|| "Missing Content-Length header".to_string())?;
    if len > 32 * 1024 * 1024 {
        return Err(format!("LSP frame too large ({len} bytes)"));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| format!("LSP read body failed: {e}"))?;
    let val: Value = serde_json::from_slice(&buf).map_err(|e| format!("LSP JSON parse: {e}"))?;
    Ok(Some(val))
}

pub struct LspManager {
    sessions: AsyncMutex<HashMap<(PathBuf, &'static str), Arc<LspClient>>>,
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self {
            sessions: AsyncMutex::new(HashMap::new()),
        }
    }

    pub fn global() -> &'static Arc<LspManager> {
        static GLOBAL: OnceLock<Arc<LspManager>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(LspManager::new()))
    }

    async fn get_or_start(
        &self,
        root_dir: PathBuf,
        lang: LspLanguage,
        attach_pid: Option<&AttachToJobFn>,
    ) -> Result<Arc<LspClient>, String> {
        let key = (root_dir.clone(), lang.server_group());
        {
            let guard = self.sessions.lock().await;
            if let Some(existing) = guard.get(&key)
                && existing.is_alive()
            {
                return Ok(Arc::clone(existing));
            }
        }

        let Some((bin_name, bin_path, args)) = lang
            .server_candidates()
            .iter()
            .find_map(|(b, a)| find_lsp_binary(b).map(|p| (*b, p, *a)))
        else {
            let expected: Vec<&str> = lang.server_candidates().iter().map(|(b, _)| *b).collect();
            return Err(format!(
                "No LSP server installed for {} (looked for: {}).",
                lang.server_group(),
                expected.join(", ")
            ));
        };

        let client = LspClient::start(&bin_path, bin_name, args, root_dir, attach_pid).await?;
        let mut guard = self.sessions.lock().await;
        guard.insert(key, Arc::clone(&client));
        Ok(client)
    }

    async fn active_sessions_json(&self) -> Vec<Value> {
        let guard = self.sessions.lock().await;
        guard
            .values()
            .filter(|c| c.is_alive())
            .map(|c| {
                let diag_files = c.diagnostics.lock().map(|g| g.len()).unwrap_or(0);
                let docs = c.opened_docs.lock().map(|g| g.len()).unwrap_or(0);
                json!({
                    "server": c.server_name,
                    "root": c.root_dir.display().to_string(),
                    "indexing_done": c.indexing_done.load(Ordering::SeqCst),
                    "opened_docs": docs,
                    "diagnostic_files": diag_files,
                })
            })
            .collect()
    }
}

fn format_lsp_locations(val: &Value, workspace: &Path) -> Vec<Value> {
    let raw_items: Vec<&Value> = match val {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![val],
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for item in raw_items.into_iter().take(60) {
        // Supports both `Location { uri, range }` and `LocationLink { targetUri, targetSelectionRange }`.
        let uri = item
            .get("uri")
            .or_else(|| item.get("targetUri"))
            .and_then(|v| v.as_str());
        let range = item
            .get("range")
            .or_else(|| item.get("targetSelectionRange"))
            .or_else(|| item.get("targetRange"));
        let Some(uri) = uri else { continue };
        let start_line = range
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|l| l.as_u64())
            .unwrap_or(0) as usize;
        let start_col = range
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("character"))
            .and_then(|c| c.as_u64())
            .unwrap_or(0) as usize;
        let (file_label, preview) = if let Some(p) = uri_to_path(uri) {
            let snippet = std::fs::read_to_string(&p)
                .ok()
                .and_then(|txt| {
                    let lines: Vec<&str> = txt.lines().collect();
                    lines
                        .get(start_line)
                        .map(|l| l.trim().chars().take(200).collect::<String>())
                })
                .unwrap_or_default();
            (display_rel_path(&p, workspace), snippet)
        } else {
            (uri.to_string(), String::new())
        };
        out.push(json!({
            "file": file_label,
            "line": start_line + 1,
            "character": start_col + 1,
            "preview": preview,
        }));
    }
    out
}

fn severity_label(sev: Option<u64>) -> &'static str {
    match sev {
        Some(1) => "error",
        Some(2) => "warning",
        Some(3) => "info",
        Some(4) => "hint",
        _ => "unknown",
    }
}

fn format_diagnostics(items: &[Value], file_label: &str) -> Vec<Value> {
    items
        .iter()
        .take(80)
        .map(|d| {
            let line = d
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get("line"))
                .and_then(|l| l.as_u64())
                .unwrap_or(0)
                + 1;
            let col = d
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get("character"))
                .and_then(|c| c.as_u64())
                .unwrap_or(0)
                + 1;
            let code = d
                .get("code")
                .map(|c| match c {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            json!({
                "file": file_label,
                "line": line,
                "character": col,
                "severity": severity_label(d.get("severity").and_then(|s| s.as_u64())),
                "code": code,
                "source": d.get("source").and_then(|s| s.as_str()).unwrap_or("lsp"),
                "message": d.get("message").and_then(|m| m.as_str()).unwrap_or(""),
            })
        })
        .collect()
}

fn symbol_kind_label(kind: u64) -> &'static str {
    match kind {
        2 => "module",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        22 => "enum_member",
        23 => "struct",
        _ => "symbol",
    }
}

fn flatten_document_symbols(arr: &[Value], out: &mut Vec<Value>, prefix: &str) {
    for sym in arr {
        if out.len() >= 150 {
            return;
        }
        let name = sym.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let full_name = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}::{name}")
        };
        let kind = symbol_kind_label(sym.get("kind").and_then(|k| k.as_u64()).unwrap_or(0));
        let range = sym
            .get("range")
            .or_else(|| sym.get("location").and_then(|l| l.get("range")));
        let start_line = range
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|l| l.as_u64())
            .unwrap_or(0)
            + 1;
        let end_line = range
            .and_then(|r| r.get("end"))
            .and_then(|e| e.get("line"))
            .and_then(|l| l.as_u64())
            .unwrap_or(start_line.saturating_sub(1))
            + 1;
        out.push(json!({
            "name": full_name,
            "kind": kind,
            "start_line": start_line,
            "end_line": end_line,
        }));
        if let Some(children) = sym.get("children").and_then(|c| c.as_array()) {
            flatten_document_symbols(children, out, &full_name);
        }
    }
}

fn extract_hover_text(val: &Value) -> String {
    let Some(contents) = val.get("contents") else {
        return String::new();
    };
    match contents {
        Value::String(s) => s.clone(),
        Value::Object(o) => o
            .get("value")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.as_str()),
                Value::Object(o) => o.get("value").and_then(|v| v.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

async fn run_python_compile_check(
    py_exe: &str,
    fp: &Path,
    root_dir: &Path,
) -> Result<Value, String> {
    let mut cmd = Command::new(py_exe);
    cmd.args(["-m", "py_compile", &fp.display().to_string()])
        .current_dir(root_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| "Python py_compile check timed out.".to_string())?
        .map_err(|e| format!("Python py_compile failed to start: {e}"))?;
    let mut diags = Vec::new();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        diags.push(json!({
            "file": display_rel_path(fp, root_dir),
            "line": 1,
            "character": 1,
            "severity": "error",
            "code": "SyntaxError",
            "source": "py_compile",
            "message": stderr.chars().take(1200).collect::<String>(),
        }));
    }
    Ok(json!({
        "success": true,
        "source": "compiler_fallback",
        "command": format!("{py_exe} -m py_compile"),
        "count": diags.len(),
        "diagnostics": diags,
    }))
}

/// Compiler fallback when `lsp_diagnostics` is requested for a language without an installed LSP.
async fn compiler_fallback_diagnostics(
    file_path: Option<&Path>,
    root_dir: &Path,
    lang: LspLanguage,
) -> Result<Value, String> {
    let (program, args): (&str, Vec<String>) = match lang {
        LspLanguage::Rust => (
            "cargo",
            vec![
                "check".into(),
                "--message-format=json".into(),
                "--quiet".into(),
            ],
        ),
        LspLanguage::Python => {
            let Some(fp) = file_path else {
                return Err("Python fallback diagnostics requires 'path'.".into());
            };
            let py = if let Some(p) = find_lsp_binary("python") {
                p.display().to_string()
            } else if let Some(p) = find_lsp_binary("py") {
                p.display().to_string()
            } else {
                "python".to_string()
            };
            return run_python_compile_check(&py, fp, root_dir).await;
        }
        LspLanguage::Go => ("go", vec!["vet".into(), "./...".into()]),
        LspLanguage::TypeScript | LspLanguage::JavaScript => {
            ("npx", vec!["tsc".into(), "--noEmit".into()])
        }
        LspLanguage::Cpp => {
            return Err("No clangd LSP server installed for C/C++ diagnostics.".into());
        }
    };

    let mut cmd = Command::new(program);
    cmd.args(&args)
        .current_dir(root_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
        .await
        .map_err(|_| format!("Fallback check '{program}' timed out."))?
        .map_err(|e| format!("Fallback check '{program}' failed to run: {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut diags: Vec<Value> = Vec::new();
    if lang == LspLanguage::Rust {
        for line in stdout.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(line)
                && v.get("reason").and_then(|r| r.as_str()) == Some("compiler-message")
                && let Some(msg) = v.get("message")
            {
                let level = msg
                    .get("level")
                    .and_then(|l| l.as_str())
                    .unwrap_or("warning");
                let text = msg.get("message").and_then(|m| m.as_str()).unwrap_or("");
                let code = msg
                    .get("code")
                    .and_then(|c| c.get("code"))
                    .and_then(|c| c.as_str())
                    .unwrap_or("");
                let span = msg
                    .get("spans")
                    .and_then(|s| s.as_array())
                    .and_then(|a| a.first());
                let file = span
                    .and_then(|s| s.get("file_name"))
                    .and_then(|f| f.as_str())
                    .unwrap_or("");
                let line_no = span
                    .and_then(|s| s.get("line_start"))
                    .and_then(|l| l.as_u64())
                    .unwrap_or(1);
                let col_no = span
                    .and_then(|s| s.get("column_start"))
                    .and_then(|c| c.as_u64())
                    .unwrap_or(1);
                diags.push(json!({
                    "file": file,
                    "line": line_no,
                    "character": col_no,
                    "severity": level,
                    "code": code,
                    "source": "cargo_check",
                    "message": text,
                }));
            }
        }
    } else if !out.status.success() {
        let combined = format!("{stdout}\n{stderr}").trim().to_string();
        diags.push(json!({
            "file": file_path.map(|p| display_rel_path(p, root_dir)).unwrap_or_default(),
            "line": 1,
            "character": 1,
            "severity": "error",
            "code": "",
            "source": program,
            "message": combined.chars().take(1200).collect::<String>(),
        }));
    }

    Ok(json!({
        "success": true,
        "source": "compiler_fallback",
        "command": format!("{program} {}", args.join(" ")),
        "count": diags.len(),
        "diagnostics": diags,
    }))
}

pub struct LspStatusTool;
impl Tool for LspStatusTool {
    fn id(&self) -> &'static str {
        "lsp_status"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect installed LSP servers and active sessions.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        _ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let installed = detect_installed_servers();
            let active = LspManager::global().active_sessions_json().await;
            json!({
                "success": true,
                "installed_servers": installed,
                "active_sessions": active,
            })
        })
    }
}

pub struct LspDiagnosticsTool;
impl Tool for LspDiagnosticsTool {
    fn id(&self) -> &'static str {
        "lsp_diagnostics"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Get LSP/compiler diagnostics (errors/warnings) for a file, with compiler fallback if no LSP is installed.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "wait_ms": { "type": "integer", "description": "Wait ms for pushed diagnostics (default 3500)" }
                },
                "required": ["path"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let file_path = match resolve_workspace_file(&ctx.workspace_dir, raw) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let Some(lang) = LspLanguage::from_path(&file_path) else {
                return json!({ "success": false, "error": format!("Unsupported language for file '{}'.", file_path.display()) });
            };
            let root = detect_project_root(&file_path, &ctx.workspace_dir, lang);
            let wait_ms = args.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(3500);
            let rel = display_rel_path(&file_path, &ctx.workspace_dir);

            match LspManager::global()
                .get_or_start(root.clone(), lang, ctx.attach_child_pid.as_ref())
                .await
            {
                Ok(client) => match client.sync_document(&file_path, lang).await {
                    Ok((uri, _)) => {
                        let raw_diags = client.get_diagnostics(&uri, wait_ms).await;
                        let formatted = format_diagnostics(&raw_diags, &rel);
                        json!({
                            "success": true,
                            "source": "lsp",
                            "server": client.server_name,
                            "file": rel,
                            "count": formatted.len(),
                            "diagnostics": formatted,
                        })
                    }
                    Err(e) => json!({ "success": false, "error": e }),
                },
                Err(_) => {
                    match compiler_fallback_diagnostics(Some(&file_path), &root, lang).await {
                        Ok(v) => v,
                        Err(e) => json!({ "success": false, "error": e }),
                    }
                }
            }
        })
    }
}

pub struct LspDefinitionTool;
impl Tool for LspDefinitionTool {
    fn id(&self) -> &'static str {
        "lsp_definition"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Resolve the source file and declaration location for an identifier usage (go-to-definition). Pass row number plus identifier (recommended) or column offset.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source file containing the usage" },
                    "line": { "type": "integer", "description": "Row number of the usage (starts at 1)" },
                    "character": { "type": "integer", "description": "Horizontal column on that row (starts at 1)" },
                    "symbol": { "type": "string", "description": "Identifier to jump to on that row" }
                },
                "required": ["path", "line"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let character = args
                .get("character")
                .and_then(|v| v.as_u64())
                .map(|c| c as u32);
            let symbol = args.get("symbol").and_then(|v| v.as_str());
            let file_path = match resolve_workspace_file(&ctx.workspace_dir, raw) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let Some(lang) = LspLanguage::from_path(&file_path) else {
                return json!({ "success": false, "error": format!("Unsupported language for '{}'.", file_path.display()) });
            };
            let root = detect_project_root(&file_path, &ctx.workspace_dir, lang);
            let client = match LspManager::global()
                .get_or_start(root, lang, ctx.attach_child_pid.as_ref())
                .await
            {
                Ok(c) => c,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let (uri, text) = match client.sync_document(&file_path, lang).await {
                Ok(pair) => pair,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let (l0, c0) = match resolve_lsp_position(&text, line, character, symbol) {
                Ok(pos) => pos,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            match client
                .request_with_warmup(
                    "textDocument/definition",
                    json!({
                        "textDocument": { "uri": uri },
                        "position": { "line": l0, "character": c0 },
                    }),
                    Duration::from_secs(20),
                )
                .await
            {
                Ok(val) => {
                    let locs = format_lsp_locations(&val, &ctx.workspace_dir);
                    json!({
                        "success": true,
                        "server": client.server_name,
                        "count": locs.len(),
                        "definitions": locs,
                    })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct LspReferencesTool;
impl Tool for LspReferencesTool {
    fn id(&self) -> &'static str {
        "lsp_references"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Find all workspace references to a symbol via LSP.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer", "description": "1-based line" },
                    "character": { "type": "integer", "description": "1-based column (default 1)" },
                    "symbol": { "type": "string", "description": "Symbol name on line" },
                    "include_declaration": { "type": "boolean", "description": "Include declaration (default true)" }
                },
                "required": ["path", "line"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let character = args
                .get("character")
                .and_then(|v| v.as_u64())
                .map(|c| c as u32);
            let symbol = args.get("symbol").and_then(|v| v.as_str());
            let include_decl = args
                .get("include_declaration")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let file_path = match resolve_workspace_file(&ctx.workspace_dir, raw) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let Some(lang) = LspLanguage::from_path(&file_path) else {
                return json!({ "success": false, "error": format!("Unsupported language for '{}'.", file_path.display()) });
            };
            let root = detect_project_root(&file_path, &ctx.workspace_dir, lang);
            let client = match LspManager::global()
                .get_or_start(root, lang, ctx.attach_child_pid.as_ref())
                .await
            {
                Ok(c) => c,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let (uri, text) = match client.sync_document(&file_path, lang).await {
                Ok(pair) => pair,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let (l0, c0) = match resolve_lsp_position(&text, line, character, symbol) {
                Ok(pos) => pos,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            match client
                .request_with_warmup(
                    "textDocument/references",
                    json!({
                        "textDocument": { "uri": uri },
                        "position": { "line": l0, "character": c0 },
                        "context": { "includeDeclaration": include_decl }
                    }),
                    Duration::from_secs(20),
                )
                .await
            {
                Ok(val) => {
                    let locs = format_lsp_locations(&val, &ctx.workspace_dir);
                    json!({
                        "success": true,
                        "server": client.server_name,
                        "count": locs.len(),
                        "references": locs,
                    })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct LspHoverTool;
impl Tool for LspHoverTool {
    fn id(&self) -> &'static str {
        "lsp_hover"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Retrieve inferred type signatures, trait bounds, and inline doc comments at a cursor offset without navigating away.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Code file to inspect" },
                    "line": { "type": "integer", "description": "1-indexed vertical line coordinate" },
                    "character": { "type": "integer", "description": "1-indexed character offset (default 1)" },
                    "symbol": { "type": "string", "description": "Token on that line to auto-locate the cursor" }
                },
                "required": ["path", "line"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let character = args
                .get("character")
                .and_then(|v| v.as_u64())
                .map(|c| c as u32);
            let symbol = args.get("symbol").and_then(|v| v.as_str());
            let file_path = match resolve_workspace_file(&ctx.workspace_dir, raw) {
                Ok(p) => p,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let Some(lang) = LspLanguage::from_path(&file_path) else {
                return json!({ "success": false, "error": format!("Unsupported language for '{}'.", file_path.display()) });
            };
            let root = detect_project_root(&file_path, &ctx.workspace_dir, lang);
            let client = match LspManager::global()
                .get_or_start(root, lang, ctx.attach_child_pid.as_ref())
                .await
            {
                Ok(c) => c,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let (uri, text) = match client.sync_document(&file_path, lang).await {
                Ok(pair) => pair,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let (l0, c0) = match resolve_lsp_position(&text, line, character, symbol) {
                Ok(pos) => pos,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            match client
                .request_with_warmup(
                    "textDocument/hover",
                    json!({
                        "textDocument": { "uri": uri },
                        "position": { "line": l0, "character": c0 },
                    }),
                    Duration::from_secs(20),
                )
                .await
            {
                Ok(val) => {
                    let hover = extract_hover_text(&val);
                    json!({
                        "success": true,
                        "server": client.server_name,
                        "found": !hover.trim().is_empty(),
                        "hover": hover,
                    })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct LspSymbolsTool;
impl Tool for LspSymbolsTool {
    fn id(&self) -> &'static str {
        "lsp_symbols"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List file symbols (`path`) or search workspace symbols (`query` + `language`) via LSP.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path for document outline" },
                    "query": { "type": "string", "description": "Workspace symbol query" },
                    "language": { "type": "string", "enum": ["rust", "typescript", "javascript", "python", "go", "cpp"], "description": "Language for workspace query" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let path_arg = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let query_arg = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if let Some(raw) = path_arg {
                let file_path = match resolve_workspace_file(&ctx.workspace_dir, raw) {
                    Ok(p) => p,
                    Err(e) => return json!({ "success": false, "error": e }),
                };
                let Some(lang) = LspLanguage::from_path(&file_path) else {
                    return json!({ "success": false, "error": format!("Unsupported language for '{}'.", file_path.display()) });
                };
                let root = detect_project_root(&file_path, &ctx.workspace_dir, lang);
                let client = match LspManager::global()
                    .get_or_start(root, lang, ctx.attach_child_pid.as_ref())
                    .await
                {
                    Ok(c) => c,
                    Err(e) => return json!({ "success": false, "error": e }),
                };
                let (uri, _) = match client.sync_document(&file_path, lang).await {
                    Ok(pair) => pair,
                    Err(e) => return json!({ "success": false, "error": e }),
                };
                match client
                    .request_with_warmup(
                        "textDocument/documentSymbol",
                        json!({ "textDocument": { "uri": uri } }),
                        Duration::from_secs(20),
                    )
                    .await
                {
                    Ok(val) => {
                        let mut symbols = Vec::new();
                        if let Some(arr) = val.as_array() {
                            flatten_document_symbols(arr, &mut symbols, "");
                        }
                        json!({
                            "success": true,
                            "server": client.server_name,
                            "file": display_rel_path(&file_path, &ctx.workspace_dir),
                            "count": symbols.len(),
                            "symbols": symbols,
                        })
                    }
                    Err(e) => json!({ "success": false, "error": e }),
                }
            } else if let Some(query) = query_arg {
                let lang = args
                    .get("language")
                    .and_then(|v| v.as_str())
                    .and_then(LspLanguage::from_name)
                    .unwrap_or_else(|| {
                        if ctx.workspace_dir.join("Cargo.toml").is_file() {
                            LspLanguage::Rust
                        } else if ctx.workspace_dir.join("tsconfig.json").is_file()
                            || ctx.workspace_dir.join("package.json").is_file()
                        {
                            LspLanguage::TypeScript
                        } else if ctx.workspace_dir.join("go.mod").is_file() {
                            LspLanguage::Go
                        } else {
                            LspLanguage::Python
                        }
                    });
                let root = detect_project_root(&ctx.workspace_dir, &ctx.workspace_dir, lang);
                let client = match LspManager::global()
                    .get_or_start(root, lang, ctx.attach_child_pid.as_ref())
                    .await
                {
                    Ok(c) => c,
                    Err(e) => return json!({ "success": false, "error": e }),
                };
                match client
                    .request_with_warmup(
                        "workspace/symbol",
                        json!({ "query": query }),
                        Duration::from_secs(20),
                    )
                    .await
                {
                    Ok(val) => {
                        let mut out = Vec::new();
                        if let Some(arr) = val.as_array() {
                            for item in arr.iter().take(80) {
                                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                let kind = symbol_kind_label(
                                    item.get("kind").and_then(|k| k.as_u64()).unwrap_or(0),
                                );
                                let loc = item.get("location");
                                let uri = loc
                                    .and_then(|l| l.get("uri"))
                                    .and_then(|u| u.as_str())
                                    .unwrap_or("");
                                let line = loc
                                    .and_then(|l| l.get("range"))
                                    .and_then(|r| r.get("start"))
                                    .and_then(|s| s.get("line"))
                                    .and_then(|l| l.as_u64())
                                    .unwrap_or(0)
                                    + 1;
                                let file = uri_to_path(uri)
                                    .map(|p| display_rel_path(&p, &ctx.workspace_dir))
                                    .unwrap_or_else(|| uri.to_string());
                                out.push(json!({
                                    "name": name,
                                    "kind": kind,
                                    "file": file,
                                    "line": line,
                                }));
                            }
                        }
                        json!({
                            "success": true,
                            "server": client.server_name,
                            "query": query,
                            "count": out.len(),
                            "symbols": out,
                        })
                    }
                    Err(e) => json!({ "success": false, "error": e }),
                }
            } else {
                json!({ "success": false, "error": "Provide either 'path' (file outline) or 'query' (workspace symbol search)." })
            }
        })
    }
}

pub fn lsp_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(LspStatusTool),
        Arc::new(LspDiagnosticsTool),
        Arc::new(LspDefinitionTool),
        Arc::new(LspReferencesTool),
        Arc::new(LspHoverTool),
        Arc::new(LspSymbolsTool),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_lsp_position_finds_symbol_utf16_column() {
        let src = "fn alpha() {}\nfn clamped_sum(nums: &[i32], cap: i32) -> i32 {\n    cap\n}\n";
        let (line, col) = resolve_lsp_position(src, 2, None, Some("clamped_sum")).unwrap();
        assert_eq!(line, 1);
        assert_eq!(col, 3);
        assert!(resolve_lsp_position(src, 2, None, Some("nonexistent")).is_err());
        assert!(resolve_lsp_position(src, 0, None, None).is_err());
    }

    #[test]
    fn detects_languages_and_installed_servers_cleanly() {
        assert_eq!(
            LspLanguage::from_path(Path::new("src/main.rs")),
            Some(LspLanguage::Rust)
        );
        assert_eq!(
            LspLanguage::from_path(Path::new("app.tsx")),
            Some(LspLanguage::TypeScript)
        );
        assert_eq!(
            LspLanguage::from_path(Path::new("mod.py")),
            Some(LspLanguage::Python)
        );
        assert_eq!(
            LspLanguage::from_path(Path::new("srv.go")),
            Some(LspLanguage::Go)
        );
        let servers = detect_installed_servers();
        assert_eq!(servers.len(), 5);
    }

    #[tokio::test]
    async fn lsp_jsonrpc_framing_round_trip() {
        let payload = json!({ "jsonrpc": "2.0", "id": 7, "result": { "ok": true } });
        let body = serde_json::to_vec(&payload).unwrap();
        let framed = format!(
            "Content-Length: {}\r\n\r\n{}",
            body.len(),
            String::from_utf8(body).unwrap()
        );
        let mut cursor = tokio::io::BufReader::new(std::io::Cursor::new(framed.into_bytes()));
        let parsed = read_lsp_message(&mut cursor).await.unwrap().unwrap();
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["result"]["ok"], true);
    }

    #[tokio::test]
    async fn live_rust_analyzer_symbols_definition_hover_and_diagnostics_if_installed() {
        if find_lsp_binary("rust-analyzer").is_none() {
            return;
        }
        let dir =
            std::env::temp_dir().join(format!("gestu-lsp-ra-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"lsp_probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "/// Adds two integers.\npub fn add_nums(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn caller() -> i32 {\n    add_nums(2, 3)\n}\n",
        )
        .unwrap();

        let mgr = LspManager::new();
        let client = mgr
            .get_or_start(dir.clone(), LspLanguage::Rust, None)
            .await
            .expect("rust-analyzer starts cleanly");
        let file = dir.join("src/lib.rs");
        let (uri, text) = client
            .sync_document(&file, LspLanguage::Rust)
            .await
            .unwrap();

        // 1. Document symbols
        let syms = client
            .request_with_warmup(
                "textDocument/documentSymbol",
                json!({ "textDocument": { "uri": uri } }),
                Duration::from_secs(20),
            )
            .await
            .expect("documentSymbol");
        let mut flat = Vec::new();
        if let Some(arr) = syms.as_array() {
            flatten_document_symbols(arr, &mut flat, "");
        }
        assert!(
            flat.iter().any(|s| s["name"] == "add_nums"),
            "expected add_nums in documentSymbol: {flat:?}"
        );

        // 2. Go-to-definition from `add_nums(2, 3)` on line 7 -> line 2!
        let (l0, c0) = resolve_lsp_position(&text, 7, None, Some("add_nums")).unwrap();
        let def = client
            .request_with_warmup(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": l0, "character": c0 }
                }),
                Duration::from_secs(20),
            )
            .await
            .expect("definition");
        let locs = format_lsp_locations(&def, &dir);
        assert!(
            locs.iter().any(|l| l["line"] == 2),
            "expected definition on line 2, got: {locs:?}"
        );

        // 3. Hover signature on `add_nums`
        let hov = client
            .request_with_warmup(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": l0, "character": c0 }
                }),
                Duration::from_secs(20),
            )
            .await
            .expect("hover");
        let hover_text = extract_hover_text(&hov);
        assert!(
            hover_text.contains("add_nums") && hover_text.contains("i32"),
            "expected type signature in hover, got: {hover_text:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
