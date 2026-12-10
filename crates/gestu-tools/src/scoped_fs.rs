use std::ffi::OsStr;
use std::fs;
use std::future::Future;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use gestu_storage::models::SharedFolderConfig;
use gestu_storage::settings::AppSettings;
use serde_json::{Value, json};
use thiserror::Error;

use crate::gates::{ActionConfirmationGate, DestructiveActionType};
use crate::registry::{Tool, ToolContext, ToolEffect};

const LIST_ENTRY_CAP: usize = 400;
const LIST_DEPTH_DEFAULT: usize = 1;
const LIST_DEPTH_WITH_PATTERN: usize = 6;
const LIST_DEPTH_MAX: usize = 8;
const SEARCH_DEPTH: usize = 10;
const SEARCH_HIT_CAP: usize = 150;
const SEARCH_MAX_FILE_BYTES: u64 = 2_000_000;
const READ_LINE_LIMIT_DEFAULT: usize = 400;
const READ_LINE_LIMIT_MAX: usize = 2_000;
const READ_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8_000;
const CRLF_SNIFF_BYTES: usize = 64 * 1024;

const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "Library",
    "Temp",
    "obj",
    "__pycache__",
    ".vs",
    "Logs",
    "build",
    ".gradle",
    ".idea",
    "target",
];

#[derive(Debug, Error)]
pub enum HostFileError {
    #[error("No shared folders configured. Add a folder in Settings -> Tools & Permissions -> Shared Folders.")]
    NoFolders,
    #[error("Access denied: {0}")]
    Denied(String),
}

#[derive(Debug, Clone)]
pub struct ResolvedHostPath {
    pub path: PathBuf,
    pub root: SharedFolderConfig,
    pub root_path: PathBuf,
    pub is_root: bool,
}

/// Sandboxed path resolver blocking `..`, symlink/junction escapes, dangling links, UNC/device prefixes.
///
/// Two modes:
/// - Settings-backed ([`ScopedHostFileResolver::new`]): roots are the user's configured
///   `settings.shared_folders()`; relative paths join `roots[0]`. This is the global
///   registry's historical behavior and is unchanged.
/// - Explicit-roots ([`ScopedHostFileResolver::new_with_roots`]): roots are supplied by the
///   caller (a per-dispatch registry binds the single `ToolContext.workspace_dir`), so the
///   fs tools, the shell cwd, and the system prompt all agree on one root. Relative paths
///   join the first explicit root; absolute paths must still fall inside an explicit root.
#[derive(Clone)]
pub struct ScopedHostFileResolver {
    settings: Option<AppSettings>,
    explicit_roots: Option<Vec<PathBuf>>,
}

impl ScopedHostFileResolver {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings: Some(settings),
            explicit_roots: None,
        }
    }

    /// Builds a resolver confined to `roots` instead of `settings.shared_folders()`.
    /// Relative paths resolve against `roots[0]`. An empty `roots` fails closed
    /// ([`HostFileError::NoFolders`]) rather than falling back to settings.
    pub fn new_with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            settings: None,
            explicit_roots: Some(roots),
        }
    }

    /// Alias for [`ScopedHostFileResolver::new_with_roots`] matching the `with_*` builder style.
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self::new_with_roots(roots)
    }

    /// The explicit roots this resolver is confined to, when it was built with them.
    pub fn explicit_roots(&self) -> Option<&[PathBuf]> {
        self.explicit_roots.as_deref()
    }

    fn configured_roots(&self) -> Vec<SharedFolderConfig> {
        if let Some(roots) = &self.explicit_roots {
            return roots
                .iter()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| SharedFolderConfig {
                    path: p.display().to_string(),
                    read_only: false,
                })
                .collect();
        }
        self.settings
            .as_ref()
            .expect("settings-backed resolver must carry settings")
            .shared_folders()
            .into_iter()
            .filter(|f| !f.path.trim().is_empty())
            .collect()
    }

    pub fn resolve(&self, input: Option<&str>, write: bool) -> Result<ResolvedHostPath, HostFileError> {
        let roots: Vec<SharedFolderConfig> = self.configured_roots();
        if roots.is_empty() {
            return Err(HostFileError::NoFolders);
        }

        let first_root = canonical_dir(&roots[0].path).ok_or_else(|| {
            HostFileError::Denied(format!("{} is not a usable folder.", roots[0].path))
        })?;

        let raw = input.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(".");
        if is_windows_device_or_unc(raw) {
            return Err(HostFileError::Denied(format!(
                "UNC or Windows device paths are not permitted: {raw}"
            )));
        }

        let candidate = Path::new(raw);
        let requested = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            first_root.join(candidate)
        };

        let canonical = realish(&requested)?;
        for folder in roots {
            let Some(root_path) = canonical_dir(&folder.path) else {
                continue;
            };
            if !is_within(&canonical, &root_path) {
                continue;
            }
            if write && folder.read_only {
                return Err(HostFileError::Denied(format!(
                    "{} is shared read-only.",
                    folder.path
                )));
            }
            let is_root = same_path(&canonical, &root_path);
            return Ok(ResolvedHostPath {
                path: canonical,
                root: folder,
                root_path,
                is_root,
            });
        }

        Err(HostFileError::Denied(format!(
            "'{raw}' resolves outside the user's shared folders."
        )))
    }
}

fn is_windows_device_or_unc(raw: &str) -> bool {
    let norm = raw.replace('/', "\\");
    norm.starts_with("\\\\") || norm.starts_with("\\??\\")
}

fn canonical_dir(path: &str) -> Option<PathBuf> {
    let canon = fs::canonicalize(path).ok()?;
    if canon.is_dir() { Some(canon) } else { None }
}

/// Resolves nearest existing ancestor using `fs::canonicalize`, rejects dangling symlinks,
/// and re-attaches non-existent lexical components cleanly.
fn realish(target: &Path) -> Result<PathBuf, HostFileError> {
    let lexically_clean = normalize_lexical(target)?;

    let mut existing = lexically_clean.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        // Check for dangling symlink before stepping above it!
        if let Ok(meta) = fs::symlink_metadata(&existing)
            && meta.file_type().is_symlink()
        {
            return Err(HostFileError::Denied(format!(
                "Dangling symlink not allowed: {}",
                existing.display()
            )));
        }
        let Some(name) = existing.file_name().map(OsStr::to_os_string) else {
            return Err(HostFileError::Denied(format!(
                "Path has no existing ancestor: {}",
                target.display()
            )));
        };
        tail.push(name);
        if !existing.pop() {
            return Err(HostFileError::Denied(format!(
                "Path has no existing ancestor: {}",
                target.display()
            )));
        }
    }

    let mut base = fs::canonicalize(&existing).map_err(|e| {
        HostFileError::Denied(format!("Could not canonicalize {}: {e}", existing.display()))
    })?;
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

fn normalize_lexical(path: &Path) -> Result<PathBuf, HostFileError> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(HostFileError::Denied(
                        "Path traverses above filesystem root".to_string(),
                    ));
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    Ok(out)
}

fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

fn is_within(candidate: &Path, root: &Path) -> bool {
    let ck = path_key(candidate);
    let rk = path_key(root).trim_end_matches(['\\', '/']).to_string();
    if ck == rk {
        return true;
    }
    let prefix = format!("{rk}{}", std::path::MAIN_SEPARATOR);
    ck.starts_with(&prefix)
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|&b| b == 0)
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn glob_matches(pattern: &str, rel: &str) -> bool {
    let norm_pat = pattern.replace('\\', "/").to_ascii_lowercase();
    let norm_rel = rel.replace('\\', "/").to_ascii_lowercase();
    let file_name = norm_rel.rsplit('/').next().unwrap_or(&norm_rel);
    if let Some(ext) = norm_pat.strip_prefix("**/*.") {
        return file_name.ends_with(&format!(".{ext}"));
    }
    if let Some(ext) = norm_pat.strip_prefix("*.") {
        return file_name.ends_with(&format!(".{ext}"));
    }
    norm_rel.contains(&norm_pat.replace('*', ""))
}

fn walk_dir<F>(
    dir: &Path,
    root_canon: &Path,
    depth_left: usize,
    cb: &mut F,
) -> bool
where
    F: FnMut(&Path, &str) -> bool,
{
    if depth_left == 0 {
        return true;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return true;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if let Ok(canon) = fs::canonicalize(&path)
            && !is_within(&canon, root_canon)
        {
            continue;
        }
        let is_dir = path.is_dir();
        if is_dir && SKIPPED_DIRS.iter().any(|&s| s.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let rel = path
            .strip_prefix(root_canon)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| name.clone());
        if !cb(&path, &rel) {
            return false;
        }
        if is_dir && !walk_dir(&path, root_canon, depth_left - 1, cb) {
            return false;
        }
    }
    true
}

async fn confirm_fs_write(
    gate: Option<&ActionConfirmationGate>,
    title: &str,
    target: &str,
    details: Vec<(String, String)>,
    action: DestructiveActionType,
) -> bool {
    let Some(g) = gate else {
        return true;
    };
    g.confirm_action(action, title, target, details, target, None)
        .await
}

/// Per-tool-instance resolver binding (Wave-2 three-roots fix).
///
/// The fs tools are shared `Arc<dyn Tool>` instances that receive only `&ToolContext` at
/// dispatch, and `ToolContext` cannot grow a field without breaking struct literals in
/// non-owned files (`gestu-tools` lib tests, `gestu-win`). So the explicit root is bound
/// to the tool instance instead: the global registry's tools carry `None` and resolve via
/// `ctx.settings.shared_folders()` exactly as before, while a per-dispatch registry
/// (see `ToolRegistry::with_context`) swaps in root-bound instances confined to that
/// dispatch's `workspace_dir`.
#[derive(Clone, Default)]
pub(crate) struct FsResolverSlot {
    resolver: Option<ScopedHostFileResolver>,
}

impl FsResolverSlot {
    fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            resolver: Some(ScopedHostFileResolver::new_with_roots(roots)),
        }
    }

    fn resolver(&self, ctx: &ToolContext) -> ScopedHostFileResolver {
        self.resolver
            .clone()
            .unwrap_or_else(|| ScopedHostFileResolver::new(ctx.settings.clone()))
    }
}

// --- 8 Scoped FS Tools ---

#[derive(Default)]
pub struct FsListTool {
    slot: FsResolverSlot,
}

impl FsListTool {
    /// Binds this tool to explicit roots (see [`FsResolverSlot`]); the default
    /// (unit/`Default`) instance resolves via `settings.shared_folders()`.
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsListTool {
    fn id(&self) -> &'static str { "fs_list" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List files/folders in the active workspace/shared folder. Relative paths resolve against the active root (the dispatch workspace root, or the first shared folder for the global registry).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "folder path (default: active root)" },
                    "pattern": { "type": "string", "description": "optional glob filter, e.g. *.rs" },
                    "depth": { "type": "integer", "description": "levels to descend (default 1, or 6 with pattern)" }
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
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false) {
                Ok(r) => r,
                Err(e) => return json!({ "success": false, "error": e.to_string() }),
            };
            if !resolved.path.exists() {
                return json!({ "success": false, "error": format!("{} does not exist.", resolved.path.display()) });
            }
            if !resolved.path.is_dir() {
                return json!({ "success": false, "error": format!("{} is not a folder.", resolved.path.display()) });
            }
            let pattern = args.get("pattern").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
            let depth = args.get("depth").and_then(|v| v.as_u64()).map(|d| d as usize)
                .filter(|&d| d > 0)
                .unwrap_or_else(|| if pattern.is_some() { LIST_DEPTH_WITH_PATTERN } else { LIST_DEPTH_DEFAULT })
                .clamp(1, LIST_DEPTH_MAX);

            let mut lines = Vec::new();
            let completed = walk_dir(&resolved.path, &resolved.root_path, depth, &mut |p, rel| {
                if let Some(pat) = pattern
                    && !glob_matches(pat, rel)
                {
                    return true;
                }
                if p.is_dir() {
                    lines.push(format!("{rel}/"));
                } else if let Ok(meta) = fs::metadata(p) {
                    lines.push(format!("{rel} ({})", format_size(meta.len())));
                } else {
                    lines.push(rel.to_string());
                }
                lines.len() < LIST_ENTRY_CAP
            });
            let mut body = format!("{}\n{}", resolved.path.display(), if lines.is_empty() { "(empty / no matches)".to_string() } else { lines.join("\n") });
            if !completed || lines.len() >= LIST_ENTRY_CAP {
                body.push_str("\n…(limit reached; narrow with pattern)");
            }
            Value::String(body)
        })
    }
}

#[derive(Default)]
pub struct FsReadTool {
    slot: FsResolverSlot,
}

impl FsReadTool {
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsReadTool {
    fn id(&self) -> &'static str { "fs_read" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read a text file with line numbers. Use offset/limit for big files.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "file path" },
                    "offset": { "type": "integer", "description": "first line (1-based)" },
                    "limit": { "type": "integer", "description": "max lines (default 400)" }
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
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if !resolved.path.exists() {
                return Value::String(format!("Error: {} does not exist.", resolved.path.display()));
            }
            if resolved.path.is_dir() {
                return Value::String(format!("Error: {} is a folder.", resolved.path.display()));
            }
            let Ok(meta) = fs::metadata(&resolved.path) else {
                return Value::String("Error: failed to stat file.".into());
            };
            if meta.len() > READ_MAX_FILE_BYTES {
                return Value::String(format!("Error: {} is {} (exceeds 16 MB read cap; use fs_search).", resolved.path.display(), format_size(meta.len())));
            }
            let Ok(bytes) = fs::read(&resolved.path) else {
                return Value::String("Error: failed to read file.".into());
            };
            if is_binary(&bytes) {
                return Value::String(format!("{} is a binary file ({}).", resolved.path.display(), format_size(bytes.len() as u64)));
            }
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as usize;
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(READ_LINE_LIMIT_DEFAULT as u64).clamp(1, READ_LINE_LIMIT_MAX as u64) as usize;
            let start = offset - 1;
            let end = (start + limit).min(lines.len());
            let mut out = format!("{} ({} lines)\n", resolved.path.display(), lines.len());
            if start < lines.len() {
                for (i, line) in lines[start..end].iter().enumerate() {
                    out.push_str(&format!("{:>5}| {line}\n", offset + i));
                }
            }
            if end < lines.len() {
                out.push_str(&format!("…(more: offset {})", offset + limit));
            }
            Value::String(out.trim_end_matches('\n').to_string())
        })
    }
}

#[derive(Default)]
pub struct FsSearchTool {
    slot: FsResolverSlot,
}

impl FsSearchTool {
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsSearchTool {
    fn id(&self) -> &'static str { "fs_search" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Search file contents (case-insensitive substring) under a shared folder.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "text to search" },
                    "path": { "type": "string", "description": "folder (default: active root)" },
                    "pattern": { "type": "string", "description": "optional glob to limit files" }
                },
                "required": ["query"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(query) = args.get("query").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
                return Value::String("Error: query is required.".into());
            };
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if !resolved.path.is_dir() {
                return Value::String(format!("Error: {} is not a folder.", resolved.path.display()));
            }
            let pattern = args.get("pattern").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
            let q_lower = query.to_ascii_lowercase();
            let mut hits = Vec::new();
            walk_dir(&resolved.path, &resolved.root_path, SEARCH_DEPTH, &mut |p, rel| {
                if p.is_dir() {
                    return true;
                }
                if let Some(pat) = pattern
                    && !glob_matches(pat, rel)
                {
                    return true;
                }
                let Ok(meta) = fs::metadata(p) else { return true; };
                if meta.len() > SEARCH_MAX_FILE_BYTES { return true; }
                let Ok(bytes) = fs::read(p) else { return true; };
                if is_binary(&bytes) { return true; }
                let text = String::from_utf8_lossy(&bytes);
                for (idx, line) in text.lines().enumerate() {
                    if line.to_ascii_lowercase().contains(&q_lower) {
                        let snippet: String = line.trim().chars().take(200).collect();
                        hits.push(format!("{rel}:{}: {snippet}", idx + 1));
                        if hits.len() >= SEARCH_HIT_CAP {
                            return false;
                        }
                    }
                }
                true
            });
            if hits.is_empty() {
                Value::String("No matches.".into())
            } else {
                Value::String(hits.join("\n"))
            }
        })
    }
}

#[derive(Default)]
pub struct FsWriteTool {
    slot: FsResolverSlot,
}

impl FsWriteTool {
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsWriteTool {
    fn id(&self) -> &'static str { "fs_write" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create or overwrite a file (parent folders created, preserves CRLF).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "file path" },
                    "content": { "type": "string", "description": "full file content" }
                },
                "required": ["path", "content"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let content_arg = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if resolved.path.is_dir() {
                return Value::String(format!("Error: {} is a folder.", resolved.path.display()));
            }
            let existed = resolved.path.exists();
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx.gates.as_ref().map(|g| g.action.as_ref()),
                "Write file",
                &target_str,
                vec![("Mode".into(), if existed { "Overwrite" } else { "Create" }.into())],
                DestructiveActionType::HostFileWrite,
            ).await {
                return Value::String("User declined fs_write.".into());
            }
            if let Some(parent) = resolved.path.parent()
                && let Err(e) = fs::create_dir_all(parent)
            {
                return Value::String(format!("Error creating parent dir: {e}"));
            }
            let mut final_content = content_arg.to_string();
            if existed && let Ok(mut f) = fs::File::open(&resolved.path) {
                let mut buf = vec![0u8; CRLF_SNIFF_BYTES];
                if let Ok(n) = f.read(&mut buf)
                    && String::from_utf8_lossy(&buf[..n]).contains("\r\n")
                    && !final_content.contains("\r\n")
                {
                    final_content = final_content.replace('\n', "\r\n");
                }
            }
            match fs::write(&resolved.path, final_content.as_bytes()) {
                Ok(()) => {
                    let size_bytes = final_content.len() as u64;
                    let name = resolved
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let message = format!(
                        "{} {} ({} lines).",
                        if existed { "Overwrote" } else { "Created" },
                        resolved.path.display(),
                        final_content.lines().count().max(1)
                    );
                    json!({
                        "success": true,
                        "message": message,
                        "created_file": {
                            "path": resolved.path.display().to_string(),
                            "name": name,
                            "size_bytes": size_bytes,
                        }
                    })
                }
                Err(e) => json!({ "success": false, "error": format!("Error writing file: {e}") }),
            }
        })
    }
}

#[derive(Default)]
pub struct FsEditTool {
    slot: FsResolverSlot,
}

impl FsEditTool {
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsEditTool {
    fn id(&self) -> &'static str { "fs_edit" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Replace an exact snippet in a file. Read the file first.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "file path" },
                    "old": { "type": "string", "description": "exact existing text" },
                    "new": { "type": "string", "description": "replacement text" },
                    "replace_all": { "type": "boolean", "description": "replace every occurrence" }
                },
                "required": ["path", "old", "new"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(old_text) = args.get("old").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                return Value::String("Error: old is required.".into());
            };
            let new_text = args.get("new").and_then(|v| v.as_str()).unwrap_or("");
            let replace_all = args.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if !resolved.path.is_file() {
                return Value::String(format!("Error: {} is not a file.", resolved.path.display()));
            }
            let Ok(raw_bytes) = fs::read(&resolved.path) else {
                return Value::String("Error: failed to read file.".into());
            };
            if is_binary(&raw_bytes) {
                return Value::String("Error: cannot edit binary file.".into());
            }
            let original = String::from_utf8_lossy(&raw_bytes).to_string();
            let crlf = original.contains("\r\n");
            let norm = if crlf { original.replace("\r\n", "\n") } else { original };
            let old_norm = old_text.replace("\r\n", "\n");
            let new_norm = new_text.replace("\r\n", "\n");
            let occurrences = norm.matches(&old_norm).count();
            if occurrences == 0 {
                return Value::String("Error: \"old\" text not found.".into());
            }
            if occurrences > 1 && !replace_all {
                return Value::String(format!("Error: \"old\" occurs {occurrences} times; add context or set replace_all."));
            }
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx.gates.as_ref().map(|g| g.action.as_ref()),
                "Edit file",
                &target_str,
                vec![("Replacements".into(), if replace_all { occurrences.to_string() } else { "1".into() })],
                DestructiveActionType::HostFileWrite,
            ).await {
                return Value::String("User declined fs_edit.".into());
            }
            let edited = if replace_all {
                norm.replace(&old_norm, &new_norm)
            } else {
                norm.replacen(&old_norm, &new_norm, 1)
            };
            let to_write = if crlf { edited.replace('\n', "\r\n") } else { edited };
            match fs::write(&resolved.path, to_write.as_bytes()) {
                Ok(()) => Value::String(format!("Edited {} ({} replacement(s)).", resolved.path.display(), if replace_all { occurrences } else { 1 })),
                Err(e) => Value::String(format!("Error writing file: {e}")),
            }
        })
    }
}

#[derive(Default)]
pub struct FsMkdirTool {
    slot: FsResolverSlot,
}

impl FsMkdirTool {
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsMkdirTool {
    fn id(&self) -> &'static str { "fs_mkdir" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create a folder and any missing parents.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "folder path" } },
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
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if resolved.path.exists() {
                return Value::String(format!("Error: {} already exists.", resolved.path.display()));
            }
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx.gates.as_ref().map(|g| g.action.as_ref()),
                "Create folder",
                &target_str,
                vec![],
                DestructiveActionType::HostFileWrite,
            ).await {
                return Value::String("User declined fs_mkdir.".into());
            }
            match fs::create_dir_all(&resolved.path) {
                Ok(()) => Value::String(format!("Created {}", resolved.path.display())),
                Err(e) => Value::String(format!("Error creating folder: {e}")),
            }
        })
    }
}

#[derive(Default)]
pub struct FsMoveTool {
    slot: FsResolverSlot,
}

impl FsMoveTool {
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsMoveTool {
    fn id(&self) -> &'static str { "fs_move" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Move or rename a file or folder. Destination must not exist.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "source path" },
                    "to": { "type": "string", "description": "destination path" }
                },
                "required": ["from", "to"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let resolver = self.slot.resolver(ctx);
            let src = match resolver.resolve(args.get("from").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            let dst = match resolver.resolve(args.get("to").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if src.is_root {
                return Value::String("Error: refusing to move a shared root folder.".into());
            }
            if !src.path.exists() {
                return Value::String(format!("Error: {} does not exist.", src.path.display()));
            }
            if dst.path.exists() {
                return Value::String(format!("Error: {} already exists.", dst.path.display()));
            }
            let src_s = src.path.display().to_string();
            let dst_s = dst.path.display().to_string();
            if !confirm_fs_write(
                ctx.gates.as_ref().map(|g| g.action.as_ref()),
                "Move file or folder",
                &src_s,
                vec![("To".into(), dst_s.clone())],
                DestructiveActionType::HostFileWrite,
            ).await {
                return Value::String("User declined fs_move.".into());
            }
            if let Some(p) = dst.path.parent() {
                let _ = fs::create_dir_all(p);
            }
            match fs::rename(&src.path, &dst.path) {
                Ok(()) => Value::String(format!("Moved {} -> {}", src.path.display(), dst.path.display())),
                Err(e) => Value::String(format!("Error moving path: {e}")),
            }
        })
    }
}

#[derive(Default)]
pub struct FsDeleteTool {
    slot: FsResolverSlot,
}

impl FsDeleteTool {
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            slot: FsResolverSlot::with_roots(roots),
        }
    }
}
impl Tool for FsDeleteTool {
    fn id(&self) -> &'static str { "fs_delete" }
    fn effect(&self) -> ToolEffect { ToolEffect::World }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Delete a single file or empty folder (never recursive, never shared roots).".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "target path" } },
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
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if resolved.is_root {
                return Value::String("Error: refusing to delete a shared root folder.".into());
            }
            if !resolved.path.exists() {
                return Value::String(format!("Error: {} does not exist.", resolved.path.display()));
            }
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx.gates.as_ref().map(|g| g.action.as_ref()),
                "Delete host file or empty folder",
                &target_str,
                vec![],
                DestructiveActionType::HostFileDelete,
            ).await {
                return Value::String("User declined fs_delete.".into());
            }
            if resolved.path.is_dir() {
                match fs::remove_dir(&resolved.path) {
                    Ok(()) => Value::String(format!("Deleted empty folder {}", resolved.path.display())),
                    Err(e) => Value::String(format!("Error deleting folder (must be empty): {e}")),
                }
            } else {
                match fs::remove_file(&resolved.path) {
                    Ok(()) => Value::String(format!("Deleted {}", resolved.path.display())),
                    Err(e) => Value::String(format!("Error deleting file: {e}")),
                }
            }
        })
    }
}

pub fn scoped_fs_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(FsListTool::default()),
        Arc::new(FsReadTool::default()),
        Arc::new(FsSearchTool::default()),
        Arc::new(FsWriteTool::default()),
        Arc::new(FsEditTool::default()),
        Arc::new(FsMkdirTool::default()),
        Arc::new(FsMoveTool::default()),
        Arc::new(FsDeleteTool::default()),
    ]
}

/// Builds the 8 fs tools bound to explicit `roots` (see [`ScopedHostFileResolver::new_with_roots`]).
/// All eight share clones of one resolver (settings-less, so later settings edits do not
/// silently re-root an already-built per-dispatch registry).
pub fn scoped_fs_tools_with_roots(roots: Vec<PathBuf>) -> Vec<Arc<dyn Tool>> {
    let resolver = ScopedHostFileResolver::new_with_roots(roots);
    let slot = || FsResolverSlot {
        resolver: Some(resolver.clone()),
    };
    vec![
        Arc::new(FsListTool { slot: slot() }) as Arc<dyn Tool>,
        Arc::new(FsReadTool { slot: slot() }),
        Arc::new(FsSearchTool { slot: slot() }),
        Arc::new(FsWriteTool { slot: slot() }),
        Arc::new(FsEditTool { slot: slot() }),
        Arc::new(FsMkdirTool { slot: slot() }),
        Arc::new(FsMoveTool { slot: slot() }),
        Arc::new(FsDeleteTool { slot: slot() }),
    ]
}

/// Returns `tools` with every scoped-fs tool replaced by a root-bound instance confined
/// to `root`; all other tool `Arc`s are shared unchanged. Used by
/// `ToolRegistry::with_context` so a per-dispatch registry's fs tools resolve relative
/// paths against that dispatch's `workspace_dir` without rebuilding the other tools.
pub fn reroot_scoped_fs_tools(tools: &[Arc<dyn Tool>], root: &Path) -> Vec<Arc<dyn Tool>> {
    let resolver = ScopedHostFileResolver::new_with_roots(vec![root.to_path_buf()]);
    let slot = FsResolverSlot {
        resolver: Some(resolver),
    };
    tools
        .iter()
        .map(|tool| -> Arc<dyn Tool> {
            match tool.id() {
                "fs_list" => Arc::new(FsListTool { slot: slot.clone() }),
                "fs_read" => Arc::new(FsReadTool { slot: slot.clone() }),
                "fs_search" => Arc::new(FsSearchTool { slot: slot.clone() }),
                "fs_write" => Arc::new(FsWriteTool { slot: slot.clone() }),
                "fs_edit" => Arc::new(FsEditTool { slot: slot.clone() }),
                "fs_mkdir" => Arc::new(FsMkdirTool { slot: slot.clone() }),
                "fs_move" => Arc::new(FsMoveTool { slot: slot.clone() }),
                "fs_delete" => Arc::new(FsDeleteTool { slot: slot.clone() }),
                _ => Arc::clone(tool),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempfile_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// F3b: an explicit-roots resolver confines relative read/write resolution to that
    /// root, and `../` escapes (relative or absolute) stay blocked.
    #[test]
    fn explicit_roots_confine_relative_paths_and_block_escapes() {
        let tmp = tempfile_dir("f3b_roots");
        let root = tmp.join("root");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();

        let resolver = ScopedHostFileResolver::new_with_roots(vec![root.clone()]);
        assert_eq!(
            resolver.explicit_roots(),
            Some([root.clone()].as_slice())
        );

        // Relative write resolves inside the explicit root; parent dirs are created by
        // the fs tools, the resolver itself just confines.
        let write_resolved = resolver.resolve(Some("sub/notes.txt"), true).unwrap();
        assert!(is_within(&write_resolved.path, &root), "{write_resolved:?}");
        assert!(!write_resolved.is_root);
        if let Some(parent) = write_resolved.path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&write_resolved.path, "hello").unwrap();

        // Relative read of the file just written lands in the same place.
        let read_resolved = resolver.resolve(Some("sub/notes.txt"), false).unwrap();
        assert_eq!(read_resolved.path, write_resolved.path);
        assert_eq!(std::fs::read_to_string(&read_resolved.path).unwrap(), "hello");

        // Default path (None) is the explicit root itself.
        let root_resolved = resolver.resolve(None, false).unwrap();
        assert!(root_resolved.is_root);

        // Escapes stay blocked: `../` relative, absolute outside, and UNC/device.
        assert!(resolver.resolve(Some("..\\outside\\secret.txt"), false).is_err());
        assert!(resolver.resolve(Some("../outside/secret.txt"), true).is_err());
        assert!(
            resolver
                .resolve(Some(&outside.join("secret.txt").display().to_string()), false)
                .is_err()
        );
        assert!(resolver.resolve(Some(r"\\?\C:\Windows\win.ini"), false).is_err());

        // The `with_roots` alias builds the same confinement.
        let alias = ScopedHostFileResolver::with_roots(vec![root.clone()]);
        assert!(alias.resolve(Some("sub/notes.txt"), false).is_ok());
        assert!(alias.resolve(Some("..\\outside\\secret.txt"), false).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// F3b (fail-closed): empty explicit roots error instead of falling back to settings.
    #[test]
    fn explicit_empty_roots_fail_closed() {
        let resolver = ScopedHostFileResolver::new_with_roots(Vec::new());
        assert!(matches!(
            resolver.resolve(Some("."), false),
            Err(HostFileError::NoFolders)
        ));
    }

    /// Regression: `scoped_fs_tools_with_roots` yields the same 8 tool ids as the
    /// settings-backed default set.
    #[test]
    fn scoped_fs_tools_with_roots_matches_default_ids() {
        let tmp = tempfile_dir("f3b_tools");
        let with_roots: Vec<&str> = scoped_fs_tools_with_roots(vec![tmp.clone()])
            .iter()
            .map(|t| t.id())
            .collect();
        let defaults: Vec<&str> = scoped_fs_tools().iter().map(|t| t.id()).collect();
        assert_eq!(with_roots, defaults);
        assert_eq!(with_roots.len(), 8);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
