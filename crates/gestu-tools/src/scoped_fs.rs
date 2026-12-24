use std::ffi::OsStr;
use std::fs;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use gestu_storage::models::SharedFolderConfig;
use gestu_storage::settings::AppSettings;
use serde_json::{Value, json};
use thiserror::Error;

use crate::gates::DestructiveActionType;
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
const READ_MAX_LINE_CHARS: usize = 2_000;
const READ_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const READ_MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8_000;
const CRLF_SNIFF_BYTES: usize = 64 * 1024;

const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".gestu-worktrees",
    "Library",
    "Temp",
    "obj",
    "__pycache__",
    ".vs",
    "Logs",
    "build",
    "dist",
    ".next",
    ".venv",
    "venv",
    "vendor",
    ".cargo",
    ".gradle",
    ".idea",
    "target",
];

#[derive(Debug, Error)]
pub enum HostFileError {
    #[error(
        "No shared folders configured. Add a folder in Settings -> Tools & Permissions -> Shared Folders."
    )]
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

    pub fn resolve(
        &self,
        input: Option<&str>,
        write: bool,
    ) -> Result<ResolvedHostPath, HostFileError> {
        let roots: Vec<SharedFolderConfig> = self.configured_roots();
        if roots.is_empty() {
            return Err(HostFileError::NoFolders);
        }

        let first_root = canonical_dir(&roots[0].path).ok_or_else(|| {
            HostFileError::Denied(format!("{} is not a usable folder.", roots[0].path))
        })?;

        let raw = input
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".");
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
        HostFileError::Denied(format!(
            "Could not canonicalize {}: {e}",
            existing.display()
        ))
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

fn compile_glob(pattern: &str) -> Option<globset::GlobMatcher> {
    let norm = pattern.trim().replace('\\', "/");
    if norm.is_empty() {
        return None;
    }
    globset::GlobBuilder::new(&norm)
        .case_insensitive(true)
        .literal_separator(false)
        .build()
        .ok()
        .map(|g| g.compile_matcher())
}

fn glob_matches_compiled(matcher: Option<&globset::GlobMatcher>, pattern: &str, rel: &str) -> bool {
    let norm_rel = rel.replace('\\', "/");
    let file_name = norm_rel.rsplit('/').next().unwrap_or(&norm_rel);
    if let Some(m) = matcher {
        if m.is_match(&norm_rel) {
            return true;
        }
        if !pattern.contains('/') && !pattern.contains('\\') && m.is_match(file_name) {
            return true;
        }
        return false;
    }
    let norm_pat = pattern.replace('\\', "/").to_ascii_lowercase();
    norm_rel
        .to_ascii_lowercase()
        .contains(&norm_pat.replace('*', ""))
}

fn is_raster_image_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "gif")
    )
}

/// Walks `dir` respecting `.gitignore` (unless `include_ignored` is true), skipping noisy build
/// folders (`.gestu-worktrees`, `target`, `node_modules`, etc.), and strictly enforcing
/// `is_within(&canon, root_canon)` on every entry so symlink/junction escapes remain blocked.
fn walk_dir_respecting_ignore<F>(
    dir: &Path,
    root_canon: &Path,
    max_depth: usize,
    include_ignored: bool,
    cb: &mut F,
) -> bool
where
    F: FnMut(&Path, &str) -> bool,
{
    let mut wb = ignore::WalkBuilder::new(dir);
    wb.hidden(false)
        .follow_links(false)
        .max_depth(Some(max_depth))
        .git_ignore(!include_ignored)
        .git_exclude(!include_ignored)
        .git_global(false)
        .ignore(!include_ignored)
        .parents(!include_ignored)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                let name = entry.file_name().to_string_lossy();
                if SKIPPED_DIRS.iter().any(|&s| s.eq_ignore_ascii_case(&name)) {
                    return false;
                }
            }
            true
        });

    for entry in wb.build().flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let path = entry.path();
        if let Ok(canon) = fs::canonicalize(path)
            && !is_within(&canon, root_canon)
        {
            continue;
        }
        let rel = path
            .strip_prefix(root_canon)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| entry.file_name().to_string_lossy().to_string());
        if !cb(path, &rel) {
            return false;
        }
    }
    true
}

pub(crate) async fn confirm_fs_write(
    ctx: &ToolContext,
    title: &str,
    target: &str,
    details: Vec<(String, String)>,
    action: DestructiveActionType,
) -> bool {
    if ctx.unattended {
        return true;
    }
    let Some(g) = ctx.gates.as_ref().map(|g| g.action.as_ref()) else {
        return true;
    };
    g.confirm_action(
        action,
        title,
        target,
        details,
        target,
        ctx.conversation_id.clone(),
    )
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
    observations: Option<Arc<crate::harness::FileObservationTracker>>,
}

impl FsResolverSlot {
    pub(crate) fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            resolver: Some(ScopedHostFileResolver::new_with_roots(roots)),
            observations: None,
        }
    }

    pub(crate) fn resolver(&self, ctx: &ToolContext) -> ScopedHostFileResolver {
        self.resolver
            .clone()
            .unwrap_or_else(|| ScopedHostFileResolver::new(ctx.settings.clone()))
    }

    pub(crate) fn observe_bytes(&self, path: &Path, bytes: &[u8]) {
        if let Some(obs) = &self.observations {
            obs.observe_bytes(path, bytes);
        }
    }

    pub(crate) fn observe_file(&self, path: &Path) {
        if let Some(obs) = &self.observations {
            let _ = obs.observe_file(path);
        }
    }

    pub(crate) fn forget(&self, path: &Path) {
        if let Some(obs) = &self.observations {
            obs.forget(path);
        }
    }
}

// --- Scoped FS Tools ---

// Single-file transfers do not follow links, open device names or overwrite files.
// Resolve each component inside the granted root, including after approval.
fn transfer_path(
    resolver: &ScopedHostFileResolver,
    raw: &str,
    write: bool,
) -> Result<PathBuf, &'static str> {
    if raw.is_empty()
        || raw != raw.trim()
        || raw.chars().any(char::is_control)
        || Path::new(raw).components().any(|c| match c {
            Component::ParentDir => true,
            Component::Normal(p) => {
                let name = p.to_string_lossy();
                let stem = name
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .trim_end()
                    .to_ascii_uppercase();
                name.contains(':')
                    || name.ends_with([' ', '.'])
                    || matches!(
                        stem.as_str(),
                        "NUL" | "AUX" | "PRN" | "CON" | "CONIN$" | "CONOUT$"
                    )
                    || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4)
            }
            Component::Prefix(_) => !Path::new(raw).is_absolute(),
            _ => false,
        })
    {
        return Err("Use a regular path within a shared folder.");
    }
    let resolved = resolver
        .resolve(Some(raw), write)
        .map_err(|_| "Path is outside the permitted folders.")?;
    let lexical = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        resolver
            .resolve(Some("."), false)
            .map_err(|_| "No shared folder.")?
            .path
            .join(raw)
    };
    if !same_path(&lexical, &resolved.path) {
        return Err("Links are not supported.");
    }
    for (index, component) in lexical.ancestors().enumerate() {
        if component.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(component) {
            Ok(m) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if m.file_attributes() & 0x400 != 0 {
                        return Err("Reparse points are not supported.");
                    }
                }
                if m.file_type().is_symlink() {
                    return Err("Links are not supported.");
                }
                if index == 0 && write {
                    return Err("Destination already exists.");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && write && index == 0 => {}
            Err(_) => return Err("Check that the source and destination folder exist."),
        }
        if same_path(component, &resolved.root_path) {
            break;
        }
    }
    Ok(resolved.path)
}

#[derive(Default)]
pub struct FsStatTool {
    slot: FsResolverSlot,
}
impl Tool for FsStatTool {
    fn id(&self) -> &'static str {
        "fs_stat"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "Get the type and size of a permitted file or folder without reading its contents."
                    .into(),
            parameters: json!({"type":"object","additionalProperties":false,"properties":{"path":{"type":"string"}},"required":["path"]}),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if !ctx.still_allowed(self) || !args.as_object().is_some_and(|o| o.len() == 1) {
                return json!({"success":false,"error":"Check the path and listing permission."});
            }
            let path = match transfer_path(
                &self.slot.resolver(ctx),
                args["path"].as_str().unwrap_or_default(),
                false,
            ) {
                Ok(path) => path,
                Err(e) => return json!({"success":false,"error":e}),
            };
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() => json!({"success":true,"name":name,"type":"directory"}),
                Ok(m) if m.is_file() => {
                    json!({"success":true,"name":name,"type":"file","bytes":m.len()})
                }
                _ => json!({"success":false,"error":"Expected an existing file or folder."}),
            }
        })
    }
}

#[derive(Default)]
pub struct FsCopyTool {
    slot: FsResolverSlot,
}
impl FsCopyTool {
    fn read_source(path: &Path) -> Result<Vec<u8>, &'static str> {
        const MAX: u64 = 4 * 1024 * 1024;
        let file = fs::File::open(path).map_err(|_| "Cannot open source.")?;
        if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX) {
            return Err("Expected a file up to 4 MiB.");
        }
        let mut data = vec![];
        file.take(MAX + 1)
            .read_to_end(&mut data)
            .map_err(|_| "Cannot read source.")?;
        if data.len() as u64 > MAX {
            return Err("Source exceeds 4 MiB.");
        }
        Ok(data)
    }
    async fn copy(&self, args: &Value, ctx: &ToolContext) -> Result<Value, &'static str> {
        if !ctx.still_allowed(self) {
            return Err("File copying is disabled.");
        }
        if !args.as_object().is_some_and(|o| {
            o.keys()
                .all(|s| matches!(s.as_str(), "path" | "destination" | "overwrite"))
        }) || args.get("overwrite").is_some_and(|v| v != false)
        {
            return Err("Only create-only copies are supported.");
        }
        let resolver = self.slot.resolver(ctx);
        let paths = || -> Result<_, &'static str> {
            Ok((
                transfer_path(
                    &resolver,
                    args["path"].as_str().ok_or("Supply the source path.")?,
                    false,
                )?,
                transfer_path(
                    &resolver,
                    args["destination"]
                        .as_str()
                        .ok_or("Supply a new destination path.")?,
                    true,
                )?,
            ))
        };
        let (source, target) = paths()?;
        let data = Self::read_source(&source)?;
        let gate = ctx.gates.as_ref().ok_or("Interactive approval required.")?;
        if !gate
            .action
            .confirm_action_mandatory(
                DestructiveActionType::FileCopy,
                "Copy file",
                format!(
                    "{} → {} ({} bytes)",
                    source.display(),
                    target.display(),
                    data.len()
                ),
                vec![
                    ("Source".into(), source.display().to_string()),
                    ("Destination".into(), target.display().to_string()),
                ],
                target.display().to_string(),
                ctx.conversation_id.clone(),
            )
            .await
        {
            return Err("Copy declined.");
        }
        let (s, t) = paths()?;
        if s != source
            || t != target
            || !ctx.still_allowed(self)
            || Self::read_source(&s)? != data
            || paths()? != (s, t)
            || !ctx.still_allowed(self)
        {
            return Err("The file or permissions changed. Review again.");
        }
        let mut file =
            fs::File::create_new(&target).map_err(|_| "Could not create a new destination.")?;
        file.write_all(&data)
            .map_err(|_| "Copy failed. The new file may be incomplete.")?;
        Ok(json!({"success":true,"bytes":data.len(),"destination":args["destination"]}))
    }
}
impl Tool for FsCopyTool {
    fn id(&self) -> &'static str {
        "fs_copy"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema{name:self.id().into(),description:"Copy one permitted file up to 4 MiB into an existing writable folder. Requires approval. Never overwrites.".into(),parameters:json!({"type":"object","additionalProperties":false,"properties":{"path":{"type":"string"},"destination":{"type":"string"},"overwrite":{"type":"boolean","enum":[false]}},"required":["path","destination"]})}
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            self.copy(&args, ctx)
                .await
                .unwrap_or_else(|e| json!({"success":false,"error":e}))
        })
    }
}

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
    fn id(&self) -> &'static str {
        "fs_list"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "List workspace/shared files with glob, .gitignore filtering, and mtime sorting."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Folder (default: root)" },
                    "pattern": { "type": "string", "description": "Glob (e.g. 'src/**/*.rs')" },
                    "depth": { "type": "integer", "description": "Max depth (default 1, or 6 with pattern)" },
                    "sort_by": { "type": "string", "enum": ["name", "mtime"], "description": "'name' (default) or 'mtime'" },
                    "include_ignored": { "type": "boolean", "description": "Include .gitignore files (default false)" }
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
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false)
            {
                Ok(r) => r,
                Err(e) => return json!({ "success": false, "error": e.to_string() }),
            };
            if !resolved.path.exists() {
                return json!({ "success": false, "error": format!("{} does not exist.", resolved.path.display()) });
            }
            if !resolved.path.is_dir() {
                return json!({ "success": false, "error": format!("{} is not a folder.", resolved.path.display()) });
            }
            let pattern = args
                .get("pattern")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let compiled = pattern.and_then(compile_glob);
            let sort_mtime = args
                .get("sort_by")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("mtime"));
            let include_ignored = args
                .get("include_ignored")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let depth = args
                .get("depth")
                .and_then(|v| v.as_u64())
                .map(|d| d as usize)
                .filter(|&d| d > 0)
                .unwrap_or_else(|| {
                    if pattern.is_some() {
                        LIST_DEPTH_WITH_PATTERN
                    } else {
                        LIST_DEPTH_DEFAULT
                    }
                })
                .clamp(1, LIST_DEPTH_MAX);

            let mut entries: Vec<(String, std::time::SystemTime)> = Vec::new();
            let cap = if sort_mtime {
                LIST_ENTRY_CAP * 4
            } else {
                LIST_ENTRY_CAP
            };
            let completed = walk_dir_respecting_ignore(
                &resolved.path,
                &resolved.root_path,
                depth,
                include_ignored,
                &mut |p, rel| {
                    if let Some(pat) = pattern
                        && !glob_matches_compiled(compiled.as_ref(), pat, rel)
                    {
                        return true;
                    }
                    let mtime = fs::metadata(p)
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    let label = if p.is_dir() {
                        format!("{rel}/")
                    } else if let Ok(meta) = fs::metadata(p) {
                        format!("{rel} ({})", format_size(meta.len()))
                    } else {
                        rel.to_string()
                    };
                    entries.push((label, mtime));
                    entries.len() < cap
                },
            );
            if sort_mtime {
                entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                entries.truncate(LIST_ENTRY_CAP);
            }
            let lines: Vec<String> = entries.into_iter().map(|(l, _)| l).collect();
            let mut body = format!(
                "{}\n{}",
                resolved.path.display(),
                if lines.is_empty() {
                    "(empty / no matches)".to_string()
                } else {
                    lines.join("\n")
                }
            );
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
    fn id(&self) -> &'static str {
        "fs_read"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read a text, Office (.docx/.xlsx/.pptx/.rtf/.eml/.msg), or Adobe (.pdf/.ai/.psd/.idml/.svg) file with line numbers.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "description": "1-based start line" },
                    "limit": { "type": "integer", "description": "Max lines (default 400)" }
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
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false)
            {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if !resolved.path.exists() {
                return Value::String(format!(
                    "Error: {} does not exist.",
                    resolved.path.display()
                ));
            }
            if resolved.path.is_dir() {
                return Value::String(format!("Error: {} is a folder.", resolved.path.display()));
            }
            let Ok(meta) = fs::metadata(&resolved.path) else {
                return Value::String("Error: failed to stat file.".into());
            };
            if meta.len() > READ_MAX_FILE_BYTES {
                return Value::String(format!(
                    "Error: {} is {} (exceeds 16 MB read cap; use fs_search).",
                    resolved.path.display(),
                    format_size(meta.len())
                ));
            }
            let Ok(bytes) = fs::read(&resolved.path) else {
                return Value::String("Error: failed to read file.".into());
            };
            self.slot.observe_bytes(&resolved.path, &bytes);
            let file_name = resolved.path.file_name().and_then(|s| s.to_str());
            let (text, header_suffix) =
                if gestu_llm::documents::is_supported_document(file_name, "") {
                    match gestu_llm::documents::extract_document_from_bytes(
                        &bytes, file_name, "", None,
                    ) {
                        Ok(doc) => (doc.text, format!(" · {}", doc.format_label)),
                        Err(e) => {
                            return Value::String(format!(
                                "Error reading {}: {e}",
                                resolved.path.display()
                            ));
                        }
                    }
                } else if is_raster_image_path(&resolved.path) && meta.len() <= READ_MAX_IMAGE_BYTES
                {
                    return json!({
                        "success": true,
                        "path": resolved.path.display().to_string(),
                        "_inline_image_path": resolved.path.display().to_string(),
                        "size_bytes": meta.len(),
                        "note": "Image attached inline for vision inspection.",
                    });
                } else if is_binary(&bytes) {
                    return Value::String(format!(
                        "{} is a binary file ({}).",
                        resolved.path.display(),
                        format_size(bytes.len() as u64)
                    ));
                } else {
                    (String::from_utf8_lossy(&bytes).into_owned(), String::new())
                };
            let lines: Vec<&str> = text.lines().collect();
            for field in ["offset", "limit"] {
                if args
                    .get(field)
                    .is_some_and(|v| v.as_u64().unwrap_or_default() == 0)
                {
                    return Value::String(format!("Error: {field} must be a positive integer."));
                }
            }
            let offset =
                usize::try_from(args["offset"].as_u64().unwrap_or(1)).unwrap_or(usize::MAX);
            let limit = args["limit"]
                .as_u64()
                .unwrap_or(READ_LINE_LIMIT_DEFAULT as u64)
                .min(READ_LINE_LIMIT_MAX as u64) as usize;
            let start = offset - 1;
            let end = start.saturating_add(limit).min(lines.len());
            let mut out = format!(
                "{} ({} lines{header_suffix})\n",
                resolved.path.display(),
                lines.len()
            );
            if start < lines.len() {
                for (i, line) in lines[start..end].iter().enumerate() {
                    if line.chars().count() > READ_MAX_LINE_CHARS {
                        let clipped: String = line.chars().take(READ_MAX_LINE_CHARS).collect();
                        out.push_str(&format!("{:>5}| {clipped}…[line truncated]\n", offset + i));
                    } else {
                        out.push_str(&format!("{:>5}| {line}\n", offset + i));
                    }
                }
            }
            if end < lines.len() {
                out.push_str(&format!("…(more: offset {})", offset + limit));
            }
            Value::String(out.trim_end_matches('\n').to_string())
        })
    }
}

/// Single-file search uses a line cursor and supports literal or regex queries.
/// An explicit file is still resolved within this tool's own allowed roots.
fn search_text_file(path: &Path, args: &Value) -> Value {
    if args.as_object().is_none_or(|fields| {
        fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "path"
                    | "query"
                    | "pattern"
                    | "offset"
                    | "limit"
                    | "max_results"
                    | "case_sensitive"
                    | "regex"
            )
        })
    }) || args.get("regex").is_some_and(|value| !value.is_boolean())
        || args
            .get("case_sensitive")
            .is_some_and(|value| !value.is_boolean())
    {
        return json!({"success":false,"error":"Single-file search supports query/pattern, regex, offset, limit/max_results, and case_sensitive."});
    }
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            args.get("pattern")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default();
    if query.trim().is_empty()
        || query.chars().count() > 512
        || query.contains(['\r', '\n', '\0', '\u{85}', '\u{2028}', '\u{2029}'])
    {
        return json!({"success":false,"error":"Search requires one line of 1 to 512 characters."});
    }
    let limit_arg = args.get("limit").or_else(|| args.get("max_results"));
    let (Some(offset), Some(limit)) = (
        args.get("offset").map_or(Some(0), Value::as_u64),
        limit_arg
            .map_or(Some(20), Value::as_u64)
            .filter(|v| *v > 0),
    ) else {
        return json!({"success":false,"error":"Use a nonnegative line offset and positive limit."});
    };
    let use_regex = args.get("regex").and_then(|v| v.as_bool()).unwrap_or(false);
    let expr = if use_regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let Ok(pattern) = regex::RegexBuilder::new(&expr)
        .case_insensitive(args["case_sensitive"] != true)
        .size_limit(1 << 20)
        .build()
    else {
        return json!({"success":false,"error":"Invalid search pattern."});
    };
    let Ok(file) = fs::File::open(path) else {
        return json!({"success":false,"error":"Cannot open the requested file."});
    };
    let mut text = String::new();
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= SEARCH_MAX_FILE_BYTES)
        || file
            .take(SEARCH_MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .is_err()
        || text.len() as u64 > SEARCH_MAX_FILE_BYTES
        || text.contains('\0')
    {
        return json!({"success":false,"error":format!("Search requires a regular UTF-8 file up to {SEARCH_MAX_FILE_BYTES} bytes.")});
    }
    let mut matches = Vec::new();
    for (index, line) in text
        .lines()
        .enumerate()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
    {
        let Some(found) = pattern.find(line) else {
            continue;
        };
        if matches.len() >= limit.min(60) as usize {
            return json!({"success":true,"count":matches.len(),"matches":matches,"truncated":true,"next_offset":index});
        }
        let end = line[found.start()..]
            .char_indices()
            .nth(220)
            .map_or(line.len(), |(i, _)| found.start() + i);
        let start = line[..end]
            .char_indices()
            .rev()
            .nth(299)
            .map_or(0, |(i, _)| i);
        let snippet: String = line[start..].chars().take(300).collect();
        matches.push(json!({"line":index+1,"text":snippet,"truncated":snippet.len()<line.len()}));
    }
    json!({"success":true,"count":matches.len(),"matches":matches,"truncated":false})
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
    fn id(&self) -> &'static str {
        "fs_search"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Search a folder or single UTF-8 file (<=2 MB) by literal or regex.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "path": { "type": "string" },
                    "offset":{"type":"integer","minimum":0,"description":"Single file line offset"},
                    "limit":{"type":"integer","minimum":1,"description":"Single file max hits (default 20, cap 60)"},
                    "pattern": { "type": "string", "description": "Folder file glob (e.g. '*.{rs,toml}')" },
                    "regex": { "type": "boolean" },
                    "case_sensitive": { "type": "boolean" },
                    "context_lines": { "type": "integer", "description": "0..6" },
                    "mode": { "type": "string", "enum": ["content", "files_with_matches", "count"] },
                    "include_ignored": { "type": "boolean" }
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
            let used_pattern_as_query = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none();
            let Some(query) = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    args.get("pattern")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
            else {
                return Value::String("Error: query is required.".into());
            };
            if args.get("path").is_some_and(|v| !v.is_string()) {
                return Value::String("Error: path must be a string.".into());
            }
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false)
            {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if resolved.path.is_file() {
                return tokio::task::spawn_blocking(move || {
                    search_text_file(&resolved.path, &args)
                })
                .await
                .unwrap_or_else(|_| json!({"success":false,"error":"File search interrupted."}));
            }
            if args.get("offset").is_some() || args.get("limit").is_some() {
                return Value::String("Error: offset and limit require a single file.".into());
            }
            if !resolved.path.is_dir() {
                return Value::String(format!(
                    "Error: {} is not a folder.",
                    resolved.path.display()
                ));
            }
            // Keep the runtime free for voice and steering. Dropping the
            // awaiting future also stops the walk at the next entry.
            let query = query.to_owned();
            let visited = crate::progress::current();
            let searching = std::sync::Arc::new(());
            let alive = std::sync::Arc::downgrade(&searching);
            let result = tokio::task::spawn_blocking(move || {
                let query = query.as_str();
                let pattern = if used_pattern_as_query {
                    None
                } else {
                    args.get("pattern")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                };
                let compiled_glob = pattern.and_then(compile_glob);
                let use_regex = args.get("regex").and_then(|v| v.as_bool()).unwrap_or(false);
                let case_sensitive = args.get("case_sensitive").and_then(|v| v.as_bool()).unwrap_or(false);
                let context_lines = args
                    .get("context_lines")
                    .and_then(|v| v.as_u64())
                    .map(|n| (n as usize).min(6))
                    .unwrap_or(0);
                let mode = args
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "content".to_string());
                let include_ignored = args
                    .get("include_ignored")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let compiled_re = if use_regex {
                    match regex::RegexBuilder::new(query)
                        .case_insensitive(!case_sensitive)
                        .size_limit(2 * 1024 * 1024)
                        .build()
                    {
                        Ok(re) => Some(re),
                        Err(e) => return Value::String(format!("Error: invalid regex '{query}': {e}")),
                    }
                } else {
                    None
                };
                let q_lower = query.to_ascii_lowercase();
                let line_matches = |line: &str| -> bool {
                    if let Some(ref re) = compiled_re {
                        re.is_match(line)
                    } else if case_sensitive {
                        line.contains(query)
                    } else {
                        line.to_ascii_lowercase().contains(&q_lower)
                    }
                };

                let mut hits = Vec::new();
                let mut hit_count = 0usize;
                let mut truncated = false;
                walk_dir_respecting_ignore(
                    &resolved.path,
                    &resolved.root_path,
                    SEARCH_DEPTH,
                    include_ignored,
                    &mut |p, rel| {
                        if alive.strong_count() == 0 { return false; }
                        if p.is_dir() {
                            return true;
                        }
                        visited.add(1);
                        if let Some(pat) = pattern
                            && !glob_matches_compiled(compiled_glob.as_ref(), pat, rel)
                        {
                            return true;
                        }
                        let Ok(meta) = fs::metadata(p) else { return true; };
                        if meta.len() > SEARCH_MAX_FILE_BYTES { return true; }
                        let Ok(bytes) = fs::read(p) else { return true; };
                        if is_binary(&bytes) { return true; }
                        let text = String::from_utf8_lossy(&bytes);
                        let lines: Vec<&str> = text.lines().collect();
                        let mut file_matches = Vec::new();
                        for (idx, line) in lines.iter().enumerate() {
                            if line_matches(line) {
                                file_matches.push(idx);
                            }
                        }
                        if file_matches.is_empty() {
                            return true;
                        }
                        match mode.as_str() {
                            "files_with_matches" => {
                                hits.push(rel.to_string());
                                hit_count += 1;
                                if hit_count >= SEARCH_HIT_CAP {
                                    truncated = true;
                                    return false;
                                }
                            }
                            "count" => {
                                hits.push(format!("{rel}: {}", file_matches.len()));
                                hit_count += 1;
                                if hit_count >= SEARCH_HIT_CAP {
                                    truncated = true;
                                    return false;
                                }
                            }
                            _ => {
                                for m_idx in file_matches {
                                    if context_lines > 0 {
                                        let lo = m_idx.saturating_sub(context_lines);
                                        let hi = (m_idx + context_lines).min(lines.len() - 1);
                                        for j in lo..=hi {
                                            let sep = if j == m_idx { ':' } else { '-' };
                                            let snippet: String = lines[j].chars().take(240).collect();
                                            hits.push(format!("{rel}{sep}{}{sep} {snippet}", j + 1));
                                        }
                                        hits.push("--".to_string());
                                    } else {
                                        let snippet: String = lines[m_idx].trim().chars().take(240).collect();
                                        hits.push(format!("{rel}:{}: {snippet}", m_idx + 1));
                                    }
                                    hit_count += 1;
                                    if hit_count >= SEARCH_HIT_CAP {
                                        truncated = true;
                                        return false;
                                    }
                                }
                            }
                        }
                        true
                    },
                );
                if hits.is_empty() {
                    Value::String("No matches.".into())
                } else {
                    let mut body = hits.join("\n");
                    if truncated {
                        body.push_str(&format!(
                            "\n…[truncated at {SEARCH_HIT_CAP} hits; narrow with path/pattern or use mode='files_with_matches']"
                        ));
                    }
                    Value::String(body)
                }
            }).await;
            drop(searching);
            result.unwrap_or_else(|e| Value::String(format!("Error: file search stopped: {e}")))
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
    fn id(&self) -> &'static str {
        "fs_write"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create or overwrite a file (parent folders created, preserves CRLF)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "file path" },
                    "content": { "type": "string", "description": "full file content" },
                    "overwrite": {"type":"boolean","description":"Set false to create only. Overwrites require the existing write permission and approval."}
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
            let Some(content_arg) = args.get("content").and_then(Value::as_str) else {
                return Value::String("Error: content must be a string.".into());
            };
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if resolved.path.is_dir() {
                return Value::String(format!("Error: {} is a folder.", resolved.path.display()));
            }
            let existed = resolved.path.exists();
            match args.get("overwrite") {
                Some(Value::Bool(false)) if existed => {
                    return Value::String("Error: file exists and overwrite is false.".into());
                }
                Some(Value::Bool(_)) | None => (),
                _ => return Value::String("Error: overwrite must be boolean.".into()),
            }
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx,
                "Write file",
                &target_str,
                vec![(
                    "Mode".into(),
                    if existed { "Overwrite" } else { "Create" }.into(),
                )],
                DestructiveActionType::HostFileWrite,
            )
            .await
            {
                return Value::String("User declined fs_write.".into());
            }
            if !ctx.still_allowed(self)
                || !resolver
                    .resolve(args["path"].as_str(), true)
                    .is_ok_and(|r| r.path == resolved.path)
            {
                return Value::String(
                    "Error: write access or destination changed during approval.".into(),
                );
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
            // A file could have appeared during approval. A create is never an overwrite.
            let write = if existed {
                fs::File::options()
                    .write(true)
                    .truncate(true)
                    .open(&resolved.path)
            } else {
                fs::File::create_new(&resolved.path)
            };
            match write.and_then(|mut file| file.write_all(final_content.as_bytes())) {
                Ok(()) => {
                    self.slot
                        .observe_bytes(&resolved.path, final_content.as_bytes());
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
    fn id(&self) -> &'static str {
        "fs_edit"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Atomically apply one edit (`old`/`new`) or sequential `edits` to a file (preserves CRLF). Read first.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old": { "type": "string", "description": "Exact existing text" },
                    "new": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean" },
                    "edits": {
                        "type": "array",
                        "description": "Atomic sequential edits",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old": { "type": "string" },
                                "new": { "type": "string" },
                                "replace_all": { "type": "boolean" }
                            },
                            "required": ["old", "new"]
                        }
                    }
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
            let edits = match args.get("edits") {
                None => std::slice::from_ref(&args),
                Some(Value::Array(batch))
                    if !batch.is_empty()
                        && ["old", "new", "replace_all"]
                            .iter()
                            .all(|key| args.get(*key).is_none()) =>
                {
                    batch.as_slice()
                }
                _ => {
                    return Value::String(
                        "Error: supply either a single edit or a nonempty edits array.".into(),
                    );
                }
            };
            let mut specs = Vec::with_capacity(edits.len());
            for (i, item) in edits.iter().enumerate() {
                let Some(old) = item["old"].as_str().filter(|s| !s.is_empty()) else {
                    return Value::String(format!(
                        "Error: edit #{} requires nonempty old text.",
                        i + 1
                    ));
                };
                let Some(new) = item["new"].as_str() else {
                    return Value::String(format!(
                        "Error: edit #{} requires an explicit new string.",
                        i + 1
                    ));
                };
                let replace_all = match item.get("replace_all") {
                    Some(Value::Bool(b)) => *b,
                    None => false,
                    _ => {
                        return Value::String(format!(
                            "Error: edit #{} replace_all must be boolean.",
                            i + 1
                        ));
                    }
                };
                specs.push((old, new, replace_all));
            }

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
            let Ok(original) = std::str::from_utf8(&raw_bytes) else {
                return Value::String("Error: cannot safely edit non-UTF-8 text.".into());
            };
            let crlf = original.contains("\r\n");
            let mut working = if crlf {
                original.replace("\r\n", "\n")
            } else {
                original.to_string()
            };
            let mut total_replacements = 0usize;
            let mut first_changed_line: Option<usize> = None;

            for (idx, (old_raw, new_raw, replace_all)) in specs.iter().enumerate() {
                let old_norm = old_raw.replace("\r\n", "\n");
                let new_norm = new_raw.replace("\r\n", "\n");
                let occurrences = working.matches(&old_norm).count();
                if occurrences > 0 {
                    if occurrences > 1 && !replace_all {
                        return Value::String(format!(
                            "Error: edit #{} \"old\" occurs {occurrences} times; add surrounding context or set replace_all.",
                            idx + 1
                        ));
                    }
                    if first_changed_line.is_none()
                        && let Some(byte_pos) = working.find(&old_norm)
                    {
                        first_changed_line =
                            Some(working[..byte_pos].bytes().filter(|&b| b == b'\n').count() + 1);
                    }
                    working = if *replace_all {
                        total_replacements += occurrences;
                        working.replace(&old_norm, &new_norm)
                    } else {
                        total_replacements += 1;
                        working.replacen(&old_norm, &new_norm, 1)
                    };
                } else if !replace_all {
                    // Trailing-whitespace-tolerant line-block fallback (only if uniquely matched).
                    let doc_lines: Vec<&str> = working.split('\n').collect();
                    let old_lines: Vec<&str> = old_norm.split('\n').collect();
                    if old_lines.len() <= doc_lines.len() {
                        let matches: Vec<usize> = (0..=doc_lines.len() - old_lines.len())
                            .filter(|&i| {
                                old_lines
                                    .iter()
                                    .enumerate()
                                    .all(|(j, o)| doc_lines[i + j].trim_end() == o.trim_end())
                            })
                            .collect();
                        if matches.len() == 1 {
                            let start_line = matches[0];
                            if first_changed_line.is_none() {
                                first_changed_line = Some(start_line + 1);
                            }
                            let mut rebuilt = Vec::with_capacity(doc_lines.len());
                            rebuilt.extend_from_slice(&doc_lines[..start_line]);
                            rebuilt.extend(new_norm.split('\n'));
                            rebuilt.extend_from_slice(&doc_lines[start_line + old_lines.len()..]);
                            working = rebuilt.join("\n");
                            total_replacements += 1;
                            continue;
                        }
                    }
                    let first_trimmed = old_norm
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .unwrap_or("");
                    let hint = if !first_trimmed.is_empty() {
                        working
                            .lines()
                            .enumerate()
                            .find(|(_, l)| l.contains(first_trimmed))
                            .map(|(ln, _)| {
                                format!(" (nearest partial line match near line {})", ln + 1)
                            })
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    return Value::String(format!(
                        "Error: edit #{} \"old\" text not found{hint}. Re-read the file with fs_read.",
                        idx + 1
                    ));
                } else {
                    return Value::String(format!(
                        "Error: edit #{} \"old\" text not found.",
                        idx + 1
                    ));
                }
            }

            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx,
                "Edit file",
                &target_str,
                vec![("Replacements".into(), total_replacements.to_string())],
                DestructiveActionType::HostFileWrite,
            )
            .await
            {
                return Value::String("User declined fs_edit.".into());
            }
            if !ctx.still_allowed(self)
                || !resolver
                    .resolve(args["path"].as_str(), true)
                    .is_ok_and(|r| r.path == resolved.path)
            {
                return Value::String(
                    "Error: edit access or destination changed during approval.".into(),
                );
            }
            if !fs::read(&resolved.path).is_ok_and(|bytes| bytes == raw_bytes) {
                return Value::String(
                    "Error: file changed during approval. Re-read and retry the edit.".into(),
                );
            }
            let to_write = if crlf {
                working.replace('\n', "\r\n")
            } else {
                working
            };
            match fs::write(&resolved.path, to_write.as_bytes()) {
                Ok(()) => {
                    self.slot
                        .observe_bytes(&resolved.path, to_write.as_bytes());
                    let loc = first_changed_line
                        .map(|l| format!(" near line {l}"))
                        .unwrap_or_default();
                    Value::String(format!(
                        "Edited {} ({total_replacements} replacement(s){loc}).",
                        resolved.path.display()
                    ))
                }
                Err(e) => Value::String(format!("Error: writing file: {e}")),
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
    fn id(&self) -> &'static str {
        "fs_mkdir"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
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
                return Value::String(format!(
                    "Error: {} already exists.",
                    resolved.path.display()
                ));
            }
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx,
                "Create folder",
                &target_str,
                vec![],
                DestructiveActionType::HostFileWrite,
            )
            .await
            {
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
    fn id(&self) -> &'static str {
        "fs_move"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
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
                ctx,
                "Move file or folder",
                &src_s,
                vec![("To".into(), dst_s.clone())],
                DestructiveActionType::HostFileWrite,
            )
            .await
            {
                return Value::String("User declined fs_move.".into());
            }
            if let Some(p) = dst.path.parent() {
                let _ = fs::create_dir_all(p);
            }
            match fs::rename(&src.path, &dst.path) {
                Ok(()) => {
                    self.slot.forget(&src.path);
                    self.slot.observe_file(&dst.path);
                    Value::String(format!(
                        "Moved {} -> {}",
                        src.path.display(),
                        dst.path.display()
                    ))
                }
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
    fn id(&self) -> &'static str {
        "fs_delete"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "Delete a single file or empty folder (never recursive, never shared roots).".into(),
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
                return Value::String(format!(
                    "Error: {} does not exist.",
                    resolved.path.display()
                ));
            }
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx,
                "Delete host file or empty folder",
                &target_str,
                vec![],
                DestructiveActionType::HostFileDelete,
            )
            .await
            {
                return Value::String("User declined fs_delete.".into());
            }
            if resolved.path.is_dir() {
                match fs::remove_dir(&resolved.path) {
                    Ok(()) => {
                        Value::String(format!("Deleted empty folder {}", resolved.path.display()))
                    }
                    Err(e) => Value::String(format!("Error deleting folder (must be empty): {e}")),
                }
            } else {
                match fs::remove_file(&resolved.path) {
                    Ok(()) => {
                        self.slot.forget(&resolved.path);
                        Value::String(format!("Deleted {}", resolved.path.display()))
                    }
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
        Arc::new(FsStatTool::default()),
        Arc::new(FsCopyTool::default()),
        Arc::new(FsSearchTool::default()),
        Arc::new(FsWriteTool::default()),
        Arc::new(FsEditTool::default()),
        Arc::new(FsMkdirTool::default()),
        Arc::new(FsMoveTool::default()),
        Arc::new(FsDeleteTool::default()),
    ]
}

/// Builds the scoped fs tools bound to explicit `roots` (see [`ScopedHostFileResolver::new_with_roots`]).
/// All tools share clones of one resolver (settings-less, so later settings edits do not
/// silently re-root an already-built per-dispatch registry).
pub fn scoped_fs_tools_with_roots(roots: Vec<PathBuf>) -> Vec<Arc<dyn Tool>> {
    let resolver = ScopedHostFileResolver::new_with_roots(roots);
    let slot = || FsResolverSlot {
        resolver: Some(resolver.clone()),
        observations: None,
    };
    vec![
        Arc::new(FsListTool { slot: slot() }) as Arc<dyn Tool>,
        Arc::new(FsReadTool { slot: slot() }),
        Arc::new(FsStatTool { slot: slot() }),
        Arc::new(FsCopyTool { slot: slot() }),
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
    reroot_scoped_fs_tools_with_observations(tools, Some(root), None)
}

pub fn reroot_scoped_fs_tools_with_observations(
    tools: &[Arc<dyn Tool>],
    root: Option<&Path>,
    observations: Option<Arc<crate::harness::FileObservationTracker>>,
) -> Vec<Arc<dyn Tool>> {
    let slot = FsResolverSlot {
        resolver: root.map(|r| ScopedHostFileResolver::new_with_roots(vec![r.to_path_buf()])),
        observations: observations.clone(),
    };
    tools
        .iter()
        .map(|tool| -> Arc<dyn Tool> {
            match tool.id() {
                "fs_list" => Arc::new(FsListTool { slot: slot.clone() }),
                "fs_read" => Arc::new(FsReadTool { slot: slot.clone() }),
                "fs_stat" => Arc::new(FsStatTool { slot: slot.clone() }),
                "fs_copy" => Arc::new(FsCopyTool { slot: slot.clone() }),
                "fs_search" => Arc::new(FsSearchTool { slot: slot.clone() }),
                "fs_write" => Arc::new(FsWriteTool { slot: slot.clone() }),
                "fs_edit" => Arc::new(FsEditTool { slot: slot.clone() }),
                "fs_mkdir" => Arc::new(FsMkdirTool { slot: slot.clone() }),
                "fs_move" => Arc::new(FsMoveTool { slot: slot.clone() }),
                "fs_delete" => Arc::new(FsDeleteTool { slot: slot.clone() }),
                "apply_patch" => match &observations {
                    Some(obs) => Arc::new(crate::patch_tool::PatchTool::with_observations(
                        Arc::clone(obs),
                    )),
                    None => Arc::clone(tool),
                },
                other => crate::documents::reroot_document_tool(other, &slot)
                    .unwrap_or_else(|| Arc::clone(tool)),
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
        assert_eq!(resolver.explicit_roots(), Some([root.clone()].as_slice()));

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
        assert_eq!(
            std::fs::read_to_string(&read_resolved.path).unwrap(),
            "hello"
        );

        // Default path (None) is the explicit root itself.
        let root_resolved = resolver.resolve(None, false).unwrap();
        assert!(root_resolved.is_root);

        // Escapes stay blocked: `../` relative, absolute outside, and UNC/device.
        assert!(
            resolver
                .resolve(Some("..\\outside\\secret.txt"), false)
                .is_err()
        );
        assert!(
            resolver
                .resolve(Some("../outside/secret.txt"), true)
                .is_err()
        );
        assert!(
            resolver
                .resolve(
                    Some(&outside.join("secret.txt").display().to_string()),
                    false
                )
                .is_err()
        );
        assert!(
            resolver
                .resolve(Some(r"\\?\C:\Windows\win.ini"), false)
                .is_err()
        );

        // The `with_roots` alias builds the same confinement.
        let alias = ScopedHostFileResolver::with_roots(vec![root.clone()]);
        assert!(alias.resolve(Some("sub/notes.txt"), false).is_ok());
        assert!(
            alias
                .resolve(Some("..\\outside\\secret.txt"), false)
                .is_err()
        );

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

    /// Regression: `scoped_fs_tools_with_roots` yields the same 10 tool ids as the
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
        assert_eq!(with_roots.len(), 10);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn fs_search_supports_regex_gitignore_context_and_modes_and_fs_edit_multiedit_is_atomic()
    {
        use gestu_crypto::InMemorySettings;
        use gestu_storage::settings::AppSettings;
        use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};

        let tmp = tempfile_dir("fs_search_edit_pro");
        std::fs::create_dir_all(tmp.join(".git")).unwrap();
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::create_dir_all(tmp.join(".gestu-worktrees/wt1")).unwrap();
        std::fs::write(tmp.join(".gitignore"), "ignored.log\n").unwrap();
        std::fs::write(tmp.join("ignored.log"), "fn secret_token_123() {}\n").unwrap();
        std::fs::write(
            tmp.join(".gestu-worktrees/wt1/dup.rs"),
            "fn token_999() {}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("src/main.rs"),
            "line1\nfn compute_42() {\n    let x = 1;\n}\nfn compute_99() {\n    let y = 2;\n}\n",
        )
        .unwrap();

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = ToolContext {
            settings: settings.clone(),
            data_dir: tmp.clone(),
            workspace_dir: tmp.clone(),
            conversation_id: Some("conv-fs".into()),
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
        };

        let search = FsSearchTool::with_roots(vec![tmp.clone()]);
        let out = search
            .execute(
                json!({
                    "query": r"fn compute_\d+\(",
                    "regex": true,
                    "pattern": "src/**/*.rs",
                    "context_lines": 1
                }),
                &ctx,
            )
            .await;
        let text = out.as_str().unwrap();
        assert!(text.contains("compute_42"), "regex hit missing: {text}");
        assert!(
            text.contains("compute_99"),
            "second regex hit missing: {text}"
        );
        assert!(
            !text.contains("ignored.log"),
            "gitignore must exclude ignored.log"
        );
        assert!(
            !text.contains(".gestu-worktrees"),
            "worktrees must be skipped"
        );

        let files_mode = search
            .execute(
                json!({ "query": "compute_", "mode": "files_with_matches" }),
                &ctx,
            )
            .await;
        assert_eq!(files_mode.as_str().unwrap().trim(), "src/main.rs");

        // Atomic multi-edit: if edit #2 fails, edit #1 must NOT touch disk.
        let edit = FsEditTool::with_roots(vec![tmp.clone()]);
        let bad_multi = edit
            .execute(
                json!({
                    "path": "src/main.rs",
                    "edits": [
                        { "old": "let x = 1;", "new": "let x = 10;" },
                        { "old": "DOES_NOT_EXIST", "new": "boom" }
                    ]
                }),
                &ctx,
            )
            .await;
        assert!(bad_multi.as_str().unwrap().starts_with("Error:"));
        assert!(
            std::fs::read_to_string(tmp.join("src/main.rs"))
                .unwrap()
                .contains("let x = 1;")
        );

        let ok_multi = edit
            .execute(
                json!({
                    "path": "src/main.rs",
                    "edits": [
                        { "old": "let x = 1;", "new": "let x = 10;" },
                        { "old": "let y = 2;", "new": "let y = 20;" }
                    ]
                }),
                &ctx,
            )
            .await;
        assert!(ok_multi.as_str().unwrap().contains("2 replacement(s)"));
        let final_src = std::fs::read_to_string(tmp.join("src/main.rs")).unwrap();
        assert!(final_src.contains("let x = 10;") && final_src.contains("let y = 20;"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
