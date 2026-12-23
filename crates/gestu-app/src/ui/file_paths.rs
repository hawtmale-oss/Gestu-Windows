//! Local file-path detection, resolution, and Windows Explorer reveal helpers
//! for the chat transcript, tool outputs, created-file cards, and attachments.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gestu_storage::models::{ChatMessage, ChatRole, MessagePart};

/// A detected local file or directory span inside a text block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedFileSpan {
    /// UTF-8 byte range inside the source text.
    pub range: Range<usize>,
    /// Resolved filesystem path (may be a file or directory).
    pub resolved: PathBuf,
}

const CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_EXISTS_ENTRIES: usize = 4096;
const MAX_SPAN_ENTRIES: usize = 512;

fn exists_cache() -> &'static Mutex<HashMap<PathBuf, (Instant, bool)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, bool)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn span_cache() -> &'static Mutex<HashMap<u64, (Instant, Arc<Vec<DetectedFileSpan>>)>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, (Instant, Arc<Vec<DetectedFileSpan>>)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clears the short-lived path-existence and span caches (call after file-creating
/// tools finish so newly written files become right-clickable immediately).
pub fn invalidate_path_cache() {
    if let Ok(mut g) = exists_cache().lock() {
        g.clear();
    }
    if let Ok(mut g) = span_cache().lock() {
        g.clear();
    }
}

/// Cached `Path::exists()` check so 60 FPS scrolling / hover repaints never spam the disk.
pub fn cached_path_exists(path: &Path) -> bool {
    let now = Instant::now();
    if let Ok(g) = exists_cache().lock()
        && let Some((ts, ok)) = g.get(path)
        && now.duration_since(*ts) < CACHE_TTL
    {
        return *ok;
    }
    let ok = path.exists();
    if let Ok(mut g) = exists_cache().lock() {
        if g.len() >= MAX_EXISTS_ENTRIES {
            g.retain(|_, (ts, _)| now.duration_since(*ts) < CACHE_TTL);
            if g.len() >= MAX_EXISTS_ENTRIES {
                g.clear();
            }
        }
        g.insert(path.to_path_buf(), (now, ok));
    }
    ok
}

/// Normalizes a path for Windows Explorer / Shell invocation:
/// - strips `\\?\UNC\` → `\\` and `\\?\` extended-length prefixes
/// - converts `/` → `\` on Windows
/// - trims trailing separators except drive roots (`C:\`)
pub fn normalize_windows_path(path: &Path) -> String {
    let mut s = path.to_string_lossy().trim().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    #[cfg(windows)]
    {
        s = s.replace('/', "\\");
    }
    // Trim redundant trailing separators unless this is a drive root like `C:\` or `\\`.
    while s.len() > 3 && (s.ends_with('\\') || s.ends_with('/')) {
        s.pop();
    }
    if s.len() == 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic() {
        s.push('\\');
    }
    s
}

/// Returns `true` if `s` is a Windows drive root such as `C:\`.
pub fn is_drive_root(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// Resolves the best existing target for Explorer reveal:
/// - If `path` exists, returns `(path, true)` meaning we can `/select` it.
/// - Otherwise walks `.parent()` up to the nearest existing ancestor directory and returns
///   `(ancestor, false)` so Explorer opens that folder instead of Quick Access.
pub fn resolve_reveal_target(path: &Path) -> (PathBuf, bool) {
    if path.exists() {
        return (path.to_path_buf(), true);
    }
    let mut cur = path.parent();
    while let Some(parent) = cur {
        if !parent.as_os_str().is_empty() && parent.exists() {
            return (parent.to_path_buf(), false);
        }
        cur = parent.parent();
    }
    (path.to_path_buf(), false)
}

/// Opens Windows Explorer with the given file or folder selected (`/select,"<path>"`).
/// If the target does not exist yet (or was deleted), opens the nearest existing parent folder.
pub fn reveal_in_explorer(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let (target, exact_exists) = resolve_reveal_target(path);
        let clean = normalize_windows_path(&target).replace('"', "");
        if clean.is_empty() {
            return Ok(());
        }

        let mut cmd = std::process::Command::new("explorer.exe");
        cmd.creation_flags(CREATE_NO_WINDOW);
        if exact_exists && !is_drive_root(&clean) {
            // `explorer.exe` expects `/select,"C:\Path With Spaces\file.ext"` verbatim;
            // `Command::arg` would quote the entire `/select,...` token which breaks on spaces.
            cmd.raw_arg(format!("/select,\"{clean}\""));
        } else {
            cmd.arg(&clean);
        }
        cmd.spawn()?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Opens a file with its default Windows application, or opens a folder in Windows Explorer.
pub fn open_path_default(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const SE_ERR_ASSOCINCOMPLETE: isize = 27;
        const SE_ERR_NOASSOC: isize = 31;

        let (target, exact_exists) = resolve_reveal_target(path);
        let clean = normalize_windows_path(&target);
        if clean.is_empty() {
            return Ok(());
        }

        let wide_path: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
        let verb_open: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
        let result = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb_open.as_ptr()),
                PCWSTR(wide_path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = result.0 as isize;
        if code > 32 {
            return Ok(());
        }

        // If Windows has no registered file association for an existing file, invoke the
        // native "How do you want to open this file?" dialog instead of doing nothing.
        if (code == SE_ERR_NOASSOC || code == SE_ERR_ASSOCINCOMPLETE)
            && exact_exists
            && target.is_file()
        {
            let verb_openas: Vec<u16> = "openas".encode_utf16().chain(Some(0)).collect();
            let openas_result = unsafe {
                ShellExecuteW(
                    None,
                    PCWSTR(verb_openas.as_ptr()),
                    PCWSTR(wide_path.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
            if openas_result.0 as isize > 32 {
                return Ok(());
            }
        }

        std::process::Command::new("explorer.exe")
            .arg(&clean)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Parses a `file://` URL (stripping `#L10-L20` line fragments and `?query`, percent-decoding)
/// into a local `PathBuf`.
pub fn parse_file_url(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if !trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"file://"))
    {
        return None;
    }
    // Strip optional `#fragment` and `?query` before parsing.
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    if let Ok(parsed) = url::Url::parse(without_query)
        && let Ok(path) = parsed.to_file_path()
    {
        return Some(path);
    }
    // Fallback for malformed Windows URLs like `file://C:/Users/foo bar/test.txt`
    let rest = without_query[7..].trim_start_matches('/');
    let decoded = percent_decode_utf8(rest);
    if looks_like_windows_drive_prefix(&decoded) {
        #[cfg(windows)]
        let normalized = decoded.replace('/', "\\");
        #[cfg(not(windows))]
        let normalized = decoded;
        return Some(PathBuf::from(normalized));
    }
    None
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Expands `~/`, `~\`, `%USERPROFILE%\`, `%USERPROFILE%/`, and `file://` URLs.
pub fn expand_user_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"file://"))
    {
        return parse_file_url(trimmed);
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix(r"~\"))
    {
        return user_home_dir().map(|h| h.join(rest));
    }
    if trimmed.as_bytes().get(..14).is_some_and(|b| {
        b[..13].eq_ignore_ascii_case(b"%USERPROFILE%") && (b[13] == b'\\' || b[13] == b'/')
    }) {
        return user_home_dir().map(|h| h.join(&trimmed[14..]));
    }
    if trimmed.eq_ignore_ascii_case("%USERPROFILE%") || trimmed == "~" {
        return user_home_dir();
    }
    if looks_like_windows_drive_prefix(trimmed) || trimmed.starts_with(r"\\") {
        return Some(PathBuf::from(trimmed));
    }
    None
}

fn looks_like_windows_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// Strips optional `:line` or `:line:col` or `#L10-L20` location suffix from a path token.
fn strip_line_suffix(s: &str) -> &str {
    // Strip `#L...` anchor if present
    let s = if let Some(idx) = s.find("#L") {
        &s[..idx]
    } else {
        s
    };
    // Strip `:123` or `:123:45` (but never strip the drive colon `C:` at index 1!)
    let mut cur = s;
    for _ in 0..2 {
        if let Some(colon) = cur.rfind(':')
            && colon > 1
            && colon + 1 < cur.len()
            && cur[colon + 1..].bytes().all(|b| b.is_ascii_digit())
        {
            cur = &cur[..colon];
        } else {
            break;
        }
    }
    cur
}

fn trim_edge_punctuation(s: &str) -> (usize, usize) {
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end
        && matches!(
            bytes[start],
            b'(' | b'[' | b'{' | b'"' | b'\'' | b'`' | b'<' | b'*' | b' ' | b'\t'
        )
    {
        start += 1;
    }
    while end > start {
        let last = bytes[end - 1];
        if matches!(
            last,
            b'"' | b'\'' | b'`' | b'>' | b'*' | b',' | b';' | b'!' | b'?' | b' ' | b'\t'
        ) {
            end -= 1;
            continue;
        }
        // Only strip closing brackets when unbalanced inside `[start..end)` so Windows
        // names like `Projects (2026)` or `Invoice (1)` stay intact while `(C:\foo.txt)` trims cleanly.
        if let Some(open) = match last {
            b')' => Some(b'('),
            b']' => Some(b'['),
            b'}' => Some(b'{'),
            _ => None,
        } {
            let slice = &bytes[start..end];
            let opens = slice.iter().filter(|&&b| b == open).count();
            let closes = slice.iter().filter(|&&b| b == last).count();
            if closes > opens {
                end -= 1;
                continue;
            }
        }
        break;
    }
    // Trim a single trailing sentence period or colon (e.g. `foo.txt.` or `C:\Dir:`)
    while end > start && matches!(bytes[end - 1], b'.' | b':') {
        // Keep `C:` intact (length 2, drive prefix)
        if bytes[end - 1] == b':' && end - start == 2 && bytes[start].is_ascii_alphabetic() {
            break;
        }
        end -= 1;
    }
    (start, end)
}

fn push_unique_dir(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, dir: PathBuf) {
    let norm = normalize_windows_path(&dir);
    let key = norm.to_ascii_lowercase();
    if !key.is_empty() && seen.insert(key) {
        out.push(PathBuf::from(norm));
    }
}

/// Extracts existing directory paths referenced inside free-form message text (plus
/// parent directories of any absolute file paths found, and named user folders like
/// Desktop / Downloads / Documents when mentioned in the text).
pub fn extract_context_dirs_from_text(text: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    // 1. Scan for explicit absolute paths / file:// URLs / ~/ / %USERPROFILE%\.
    let spans = detect_absolute_and_file_url_spans(text, &[]);
    for span in spans {
        if cached_path_exists(&span.resolved) {
            if span.resolved.is_dir() {
                push_unique_dir(&mut dirs, &mut seen, span.resolved);
            } else if let Some(parent) = span.resolved.parent()
                && cached_path_exists(parent)
            {
                push_unique_dir(&mut dirs, &mut seen, parent.to_path_buf());
            }
        }
    }

    // 2. If the text mentions well-known user folders by name, add them as low-priority
    //    fallback directories (only ever matched when `dir.join(filename).exists()` is true).
    if let Some(home) = user_home_dir() {
        let lower = text.to_ascii_lowercase();
        for (needle, folder) in [
            ("desktop", "Desktop"),
            ("downloads", "Downloads"),
            ("documents", "Documents"),
            ("pictures", "Pictures"),
            ("videos", "Videos"),
            ("music", "Music"),
        ] {
            if lower.contains(needle) {
                let candidate = home.join(folder);
                if cached_path_exists(&candidate) {
                    push_unique_dir(&mut dirs, &mut seen, candidate);
                }
            }
        }
    }

    dirs
}

/// Collects candidate base directories from recent tool calls / tool results in the
/// conversation (e.g. `fs_list`, `fs_glob`, `fs_read`, `doc_*`, `execute_shell_command`),
/// plus `workspace_root`.
pub fn extract_context_dirs_from_conversation(
    messages: &[ChatMessage],
    workspace_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    // Scan newest messages first so the most recently inspected directory wins on collisions.
    for msg in messages.iter().rev().take(24) {
        // Created files always carry full paths.
        for cf in &msg.created_files {
            let p = PathBuf::from(&cf.path);
            if let Some(parent) = p.parent()
                && cached_path_exists(parent)
            {
                push_unique_dir(&mut dirs, &mut seen, parent.to_path_buf());
            }
        }
        // User attachments often carry original local paths.
        for att in &msg.attachments {
            if let Some(uri) = &att.uri {
                let p = PathBuf::from(uri);
                if let Some(parent) = p.parent()
                    && cached_path_exists(parent)
                {
                    push_unique_dir(&mut dirs, &mut seen, parent.to_path_buf());
                }
            }
        }
        // Tool calls & tool results frequently contain JSON `"path"`, `"dir"`, `"cwd"`, etc.
        if msg.role == ChatRole::Assistant {
            for part in msg.tool_calls() {
                if let MessagePart::ToolCall { arguments, .. } = part {
                    extract_dirs_from_json_str(arguments, &mut dirs, &mut seen);
                }
            }
        } else if msg.role == ChatRole::Tool
            && let Some((_, _, content, _)) = msg.tool_result()
        {
            extract_dirs_from_json_str(content, &mut dirs, &mut seen);
        }
    }

    if let Some(ws) = workspace_root
        && cached_path_exists(ws)
    {
        push_unique_dir(&mut dirs, &mut seen, ws.to_path_buf());
    }

    dirs
}

fn extract_dirs_from_json_str(raw: &str, dirs: &mut Vec<PathBuf>, seen: &mut HashSet<String>) {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') {
        return;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return;
    };
    collect_dirs_from_json_value(&val, 0, dirs, seen);
}

fn collect_dirs_from_json_value(
    val: &serde_json::Value,
    depth: usize,
    dirs: &mut Vec<PathBuf>,
    seen: &mut HashSet<String>,
) {
    if depth > 3 {
        return;
    }
    match val {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                if matches!(
                    kl.as_str(),
                    "path"
                        | "dir"
                        | "directory"
                        | "cwd"
                        | "folder"
                        | "root"
                        | "working_dir"
                        | "file_path"
                        | "output_path"
                        | "target_path"
                ) && let Some(s) = v.as_str()
                {
                    let candidate = expand_user_path(s).unwrap_or_else(|| PathBuf::from(s));
                    if candidate.is_absolute() && cached_path_exists(&candidate) {
                        if candidate.is_dir() {
                            push_unique_dir(dirs, seen, candidate);
                        } else if let Some(parent) = candidate.parent()
                            && cached_path_exists(parent)
                        {
                            push_unique_dir(dirs, seen, parent.to_path_buf());
                        }
                    }
                } else if v.is_object() || v.is_array() {
                    collect_dirs_from_json_value(v, depth + 1, dirs, seen);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter().take(16) {
                if item.is_object() {
                    collect_dirs_from_json_value(item, depth + 1, dirs, seen);
                }
            }
        }
        _ => {}
    }
}

/// Resolves a candidate path string against `base_dirs`.
/// - Absolute / `file://` / `~/` / `%USERPROFILE%\` paths resolve directly (accepted if the
///   path exists OR if `allow_existing_parent` is true and its immediate parent directory exists).
/// - Relative paths & bare filenames resolve against `base_dirs` and are ONLY accepted when
///   the resolved path actually exists on disk.
pub fn resolve_candidate_path(
    raw: &str,
    base_dirs: &[PathBuf],
    allow_existing_parent: bool,
) -> Option<PathBuf> {
    let trimmed = strip_line_suffix(raw.trim());
    if trimmed.is_empty() || trimmed.len() > 400 || trimmed.contains('\n') || trimmed.contains('\r')
    {
        return None;
    }
    // Reject web / mailto / javascript schemes.
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("data:")
    {
        return None;
    }

    if let Some(abs) = expand_user_path(trimmed) {
        if cached_path_exists(&abs) {
            return Some(abs);
        }
        if allow_existing_parent
            && let Some(parent) = abs.parent()
            && !parent.as_os_str().is_empty()
            && parent.components().count() >= 2
            && cached_path_exists(parent)
        {
            return Some(abs);
        }
        return None;
    }

    // Relative path or bare filename: must NOT look like a URL or pure number/punctuation.
    if trimmed.contains("://")
        || trimmed.starts_with('-')
        || trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '/' || c == '\\')
    {
        return None;
    }

    let cleaned = trimmed.trim_start_matches("./").trim_start_matches(".\\");
    if cleaned.is_empty() {
        return None;
    }
    for base in base_dirs {
        let joined = base.join(cleaned);
        if cached_path_exists(&joined) {
            return Some(joined);
        }
    }
    None
}

fn overlaps_any(range: &Range<usize>, occupied: &[Range<usize>]) -> bool {
    occupied
        .iter()
        .any(|o| range.start < o.end && o.start < range.end)
}

/// Scans `text` for explicit `file://` URLs and absolute paths (`C:\...`, `\\server\...`,
/// `~/...`, `%USERPROFILE%\...`), skipping any `occupied` byte ranges.
fn detect_absolute_and_file_url_spans(
    text: &str,
    occupied: &[Range<usize>],
) -> Vec<DetectedFileSpan> {
    let mut out: Vec<DetectedFileSpan> = Vec::new();
    let mut used: Vec<Range<usize>> = occupied.to_vec();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // 1. Bare `file://...` URL (compare raw ASCII bytes so multi-byte UTF-8 never panics)
        if i + 7 < len
            && bytes[i..i + 7].eq_ignore_ascii_case(b"file://")
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let mut end = i + 7;
            while end < len
                && !matches!(
                    bytes[end],
                    b' ' | b'\t' | b'\n' | b'\r' | b')' | b']' | b'>' | b'"' | b'\'' | b'`'
                )
            {
                end += 1;
            }
            let (ts, te) = trim_edge_punctuation(&text[i..end]);
            let range = (i + ts)..(i + te);
            if !range.is_empty()
                && !overlaps_any(&range, &used)
                && let Some(resolved) = parse_file_url(&text[range.clone()])
            {
                used.push(range.clone());
                out.push(DetectedFileSpan { range, resolved });
                i = end;
                continue;
            }
        }

        // 2. Absolute Windows drive path `C:\...` or `C:/...`, UNC `\\host\share\...`,
        //    `~/...` / `~\...`, or `%USERPROFILE%\...`.
        let prev_ok = i == 0
            || !bytes[i - 1].is_ascii_alphanumeric()
                && !matches!(bytes[i - 1], b':' | b'\\' | b'/' | b'_');

        let is_drive = prev_ok
            && i + 2 < len
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/');
        let is_unc = prev_ok
            && i + 3 < len
            && bytes[i] == b'\\'
            && bytes[i + 1] == b'\\'
            && bytes[i + 2].is_ascii_alphanumeric();
        let is_tilde = prev_ok
            && i + 1 < len
            && bytes[i] == b'~'
            && (bytes[i + 1] == b'\\' || bytes[i + 1] == b'/');
        let is_userprofile = prev_ok
            && i + 14 < len
            && bytes[i..i + 13].eq_ignore_ascii_case(b"%USERPROFILE%")
            && (bytes[i + 13] == b'\\' || bytes[i + 13] == b'/');

        if is_drive || is_unc || is_tilde || is_userprofile {
            // Find the clause boundary (never cross newlines, quotes, backticks, pipes, etc.).
            let mut clause_end = i;
            while clause_end < len
                && !matches!(
                    bytes[clause_end],
                    b'\n' | b'\r' | b'`' | b'"' | b'\'' | b'|' | b'<' | b'>' | b';'
                )
            {
                clause_end += 1;
            }

            // Collect candidate word-boundary endpoints (up to 8 space-separated words) so
            // paths containing spaces like `C:\Users\Alex\My Documents\Q4 Report.docx` resolve cleanly!
            let mut ends: Vec<usize> = Vec::new();
            let mut pos = i;
            let mut spaces = 0usize;
            while pos < clause_end {
                if bytes[pos] == b' ' || bytes[pos] == b'\t' {
                    if pos > i {
                        ends.push(pos);
                    }
                    spaces += 1;
                    if spaces >= 8 {
                        break;
                    }
                    while pos < clause_end && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
                        pos += 1;
                    }
                } else {
                    pos += 1;
                }
            }
            if pos > i && (ends.last().copied() != Some(pos)) {
                ends.push(pos);
            }

            // Try longest-existing path first (handles spaces inside folder/file names!).
            let mut matched: Option<(Range<usize>, PathBuf)> = None;
            for &cand_end in ends.iter().rev() {
                let raw_slice = &text[i..cand_end];
                let (ts, te) = trim_edge_punctuation(raw_slice);
                if te <= ts {
                    continue;
                }
                let range = (i + ts)..(i + te);
                if overlaps_any(&range, &used) {
                    continue;
                }
                if let Some(resolved) = resolve_candidate_path(&text[range.clone()], &[], false) {
                    matched = Some((range, resolved));
                    break;
                }
            }

            // Fallback: if nothing exists verbatim, accept the first non-space token if its
            // parent directory exists on disk (e.g., deleted/not-yet-created file inside a real folder).
            if matched.is_none()
                && let Some(&first_end) = ends.first()
            {
                let raw_slice = &text[i..first_end];
                let (ts, te) = trim_edge_punctuation(raw_slice);
                if te > ts {
                    let range = (i + ts)..(i + te);
                    if !overlaps_any(&range, &used)
                        && let Some(resolved) =
                            resolve_candidate_path(&text[range.clone()], &[], true)
                    {
                        matched = Some((range, resolved));
                    }
                }
            }

            if let Some((range, resolved)) = matched {
                let advance = range.end;
                used.push(range.clone());
                out.push(DetectedFileSpan { range, resolved });
                i = advance;
                continue;
            }
        }

        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }

    out
}

/// Detects all local files and directories in `text`, respecting existing markdown link ranges
/// and inline code ranges. Results are cached for 5 seconds for smooth 60 FPS UI rendering.
pub fn detect_local_paths_in_text(
    text: &str,
    existing_links: &[Range<usize>],
    code_ranges: &[Range<usize>],
    base_dirs: &[PathBuf],
    allow_bare_names: bool,
) -> Arc<Vec<DetectedFileSpan>> {
    if text.trim().is_empty() {
        return Arc::new(Vec::new());
    }

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    existing_links.hash(&mut hasher);
    code_ranges.hash(&mut hasher);
    for d in base_dirs {
        d.hash(&mut hasher);
    }
    allow_bare_names.hash(&mut hasher);
    let cache_key = hasher.finish();

    let now = Instant::now();
    if let Ok(g) = span_cache().lock()
        && let Some((ts, cached)) = g.get(&cache_key)
        && now.duration_since(*ts) < CACHE_TTL
    {
        return Arc::clone(cached);
    }

    let result = Arc::new(detect_local_paths_uncached(
        text,
        existing_links,
        code_ranges,
        base_dirs,
        allow_bare_names,
    ));

    if let Ok(mut g) = span_cache().lock() {
        if g.len() >= MAX_SPAN_ENTRIES {
            g.retain(|_, (ts, _)| now.duration_since(*ts) < CACHE_TTL);
            if g.len() >= MAX_SPAN_ENTRIES {
                g.clear();
            }
        }
        g.insert(cache_key, (now, Arc::clone(&result)));
    }

    result
}

fn detect_local_paths_uncached(
    text: &str,
    existing_links: &[Range<usize>],
    code_ranges: &[Range<usize>],
    base_dirs: &[PathBuf],
    allow_bare_names: bool,
) -> Vec<DetectedFileSpan> {
    let mut out: Vec<DetectedFileSpan> = Vec::new();
    let mut used: Vec<Range<usize>> = existing_links.to_vec();

    // Combine base_dirs with any existing directories mentioned inside this very text block.
    let mut effective_dirs: Vec<PathBuf> = extract_context_dirs_from_text(text);
    let mut seen_dirs: HashSet<String> = effective_dirs
        .iter()
        .map(|d| normalize_windows_path(d).to_ascii_lowercase())
        .collect();
    for d in base_dirs {
        push_unique_dir(&mut effective_dirs, &mut seen_dirs, d.clone());
    }

    // Pass 1: Inline code spans (`C:\Users\...\My File.docx`, `crates/foo/bar.rs:42`, `report.pdf`, `Projects`).
    // Checking inline code first gives exact boundaries even for filenames with spaces!
    for cr in code_ranges {
        if cr.start >= cr.end || cr.end > text.len() || overlaps_any(cr, &used) {
            continue;
        }
        let slice = &text[cr.clone()];
        let (ts, te) = trim_edge_punctuation(slice);
        if te <= ts {
            continue;
        }
        let sub_range = (cr.start + ts)..(cr.start + te);
        let sub_text = &text[sub_range.clone()];
        // Avoid linking tiny 1-2 char code tokens like `a`, `i`, `rs` unless they have a dot/slash.
        if sub_text.len() < 3
            && !sub_text.contains('.')
            && !sub_text.contains('\\')
            && !sub_text.contains('/')
        {
            continue;
        }
        if let Some(resolved) = resolve_candidate_path(sub_text, &effective_dirs, true) {
            used.push(sub_range.clone());
            out.push(DetectedFileSpan {
                range: sub_range,
                resolved,
            });
        }
    }

    // Pass 2: Explicit `file://` URLs and absolute paths anywhere in the text.
    for span in detect_absolute_and_file_url_spans(text, &used) {
        used.push(span.range.clone());
        out.push(span);
    }

    if !effective_dirs.is_empty() {
        // Pass 3: Whole-line / leading-item file or folder names in lists & table cells
        // (handles filenames with spaces like `- Q4 Budget Report.docx (42 KB)` or `| My Folder |`).
        if allow_bare_names {
            for line_range in split_line_ranges(text) {
                let line = &text[line_range.clone()];
                // Try the whole trimmed line, and also the leading segment before ` — `, ` - `, ` (`, `: `, ` | `.
                let mut prefixes: Vec<usize> = vec![line.len()];
                for sep in [" — ", " – ", " - ", " (", ": ", "\t"] {
                    if let Some(pos) = line.find(sep)
                        && pos > 0
                    {
                        prefixes.push(pos);
                    }
                }
                for end_rel in prefixes {
                    let (ts, te) = trim_edge_punctuation(&line[..end_rel]);
                    if te <= ts {
                        continue;
                    }
                    let cand_range = (line_range.start + ts)..(line_range.start + te);
                    let cand_str = &text[cand_range.clone()];
                    if cand_str.len() < 2 || overlaps_any(&cand_range, &used) {
                        continue;
                    }
                    // Only treat multi-word bare strings as files if they actually exist on disk.
                    if let Some(resolved) = resolve_candidate_path(cand_str, &effective_dirs, false)
                    {
                        used.push(cand_range.clone());
                        out.push(DetectedFileSpan {
                            range: cand_range,
                            resolved,
                        });
                        break;
                    }
                }
            }
        }

        // Pass 4: Token-level relative paths (`crates/gestu-app/src/main.rs`) and
        // filename-with-extension / trailing-slash tokens (`report.docx`, `Downloads/`).
        for tok_range in split_whitespace_token_ranges(text) {
            if overlaps_any(&tok_range, &used) {
                continue;
            }
            let raw_tok = &text[tok_range.clone()];
            let (ts, te) = trim_edge_punctuation(raw_tok);
            if te <= ts {
                continue;
            }
            let range = (tok_range.start + ts)..(tok_range.start + te);
            if overlaps_any(&range, &used) {
                continue;
            }
            let tok = &text[range.clone()];
            if tok.contains("://") || tok.len() < 3 {
                continue;
            }
            let has_sep = tok.contains('/') || tok.contains('\\');
            let looks_like_file = has_sep
                || has_plausible_extension(tok)
                || (allow_bare_names && (raw_tok.ends_with('/') || raw_tok.ends_with('\\')));
            if !looks_like_file {
                continue;
            }
            if let Some(resolved) = resolve_candidate_path(tok, &effective_dirs, false) {
                used.push(range.clone());
                out.push(DetectedFileSpan { range, resolved });
            }
        }
    }

    out.sort_by_key(|s| s.range.start);
    out
}

fn has_plausible_extension(tok: &str) -> bool {
    let base = strip_line_suffix(tok);
    let Some(dot) = base.rfind('.') else {
        return false;
    };
    if dot == 0 || dot + 1 >= base.len() {
        return false;
    }
    let ext = &base[dot + 1..];
    (1..=10).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn split_line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            if idx > start {
                ranges.push(start..idx);
            }
            start = idx + 1;
        }
    }
    if start < text.len() {
        ranges.push(start..text.len());
    }
    ranges
}

fn split_whitespace_token_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                ranges.push(s..idx);
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        ranges.push(s..text.len());
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_windows_path_cleans_slashes_and_verbatim_prefix() {
        assert_eq!(
            normalize_windows_path(Path::new(r"\\?\C:\Users\Test\My Docs\file.txt")),
            r"C:\Users\Test\My Docs\file.txt"
        );
        assert_eq!(
            normalize_windows_path(Path::new(r"\\?\UNC\server\share\dir\file.txt")),
            r"\\server\share\dir\file.txt"
        );
        assert_eq!(
            normalize_windows_path(Path::new(r"\\?\UNC\server\share\dir\")),
            r"\\server\share\dir"
        );
        assert_eq!(
            normalize_windows_path(Path::new("C:/Users/Test/folder/")),
            r"C:\Users\Test\folder"
        );
        assert_eq!(
            normalize_windows_path(Path::new(r"C:\Users\Test\folder\\\")),
            r"C:\Users\Test\folder"
        );
        assert_eq!(normalize_windows_path(Path::new("C:/")), r"C:\");
        assert_eq!(normalize_windows_path(Path::new("C:")), r"C:\");
    }

    #[test]
    fn is_drive_root_recognizes_drive_roots_only() {
        assert!(is_drive_root(r"C:\"));
        assert!(is_drive_root("D:/"));
        assert!(is_drive_root(r"z:\"));
        assert!(!is_drive_root(r"C:\Users"));
        assert!(!is_drive_root(r"\\server\share"));
        assert!(!is_drive_root("C:"));
        assert!(!is_drive_root(""));
        assert!(!is_drive_root(r"1:\"));
    }

    #[test]
    fn parse_file_url_decodes_spaces_and_strips_line_fragment() {
        let parsed = parse_file_url("file:///C:/Users/Test/My%20Docs/notes.md#L10-L20")
            .expect("should parse file url");
        assert_eq!(
            normalize_windows_path(&parsed),
            r"C:\Users\Test\My Docs\notes.md"
        );
    }

    #[test]
    fn detect_local_paths_finds_absolute_relative_and_bare_listed_files() {
        let tmp =
            std::env::temp_dir().join(format!("gestu_file_paths_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Sub Folder")).unwrap();
        let spaced = tmp.join("Q4 Budget Report.docx");
        let simple = tmp.join("notes.md");
        let nested = tmp.join("Sub Folder").join("readme.txt");
        std::fs::write(&spaced, b"x").unwrap();
        std::fs::write(&simple, b"y").unwrap();
        std::fs::write(&nested, b"z").unwrap();
        invalidate_path_cache();

        // 1. Absolute path with spaces in plain text
        let line1 = format!("Saved to {} successfully.", spaced.display());
        let spans1 = detect_local_paths_in_text(&line1, &[], &[], &[], false);
        assert_eq!(
            spans1.len(),
            1,
            "expected 1 span in {line1:?}, got {spans1:?}"
        );
        assert_eq!(
            &line1[spans1[0].range.clone()],
            spaced.display().to_string()
        );

        // 2. Bare filename with spaces in a bullet list item resolved via base_dirs
        let line2 = "Q4 Budget Report.docx (42 KB)";
        let spans2 = detect_local_paths_in_text(line2, &[], &[], std::slice::from_ref(&tmp), true);
        assert_eq!(
            spans2.len(),
            1,
            "expected 1 span in {line2:?}, got {spans2:?}"
        );
        assert_eq!(&line2[spans2[0].range.clone()], "Q4 Budget Report.docx");
        assert_eq!(spans2[0].resolved, spaced);

        // 3. Relative path with line number in inline code
        let line3 = "See notes.md:12 for details.";
        let code_start = line3.find("notes.md:12").unwrap();
        let code_range = code_start..(code_start + "notes.md:12".len());
        let spans3 = detect_local_paths_in_text(
            line3,
            &[],
            &[code_range.clone()],
            std::slice::from_ref(&tmp),
            false,
        );
        assert_eq!(spans3.len(), 1);
        assert_eq!(spans3[0].range, code_range);
        assert_eq!(spans3[0].resolved, simple);

        // 4. Relative path with separator in plain text
        let line4 = "Open Sub Folder/readme.txt? No, check notes.md here.";
        let spans4 = detect_local_paths_in_text(line4, &[], &[], std::slice::from_ref(&tmp), false);
        assert!(
            spans4.iter().any(|s| s.resolved == simple),
            "expected notes.md in {spans4:?}"
        );

        // 5. Non-existent bare word never falsely links
        let line5 = "This is just normal prose with hello.world and nothing real.";
        let spans5 = detect_local_paths_in_text(line5, &[], &[], std::slice::from_ref(&tmp), true);
        assert!(
            spans5.is_empty(),
            "expected no false positives, got {spans5:?}"
        );

        // 6. Folder with balanced parentheses like `Projects (2026)` stays intact
        let paren_dir = tmp.join("Projects (2026)");
        std::fs::create_dir_all(&paren_dir).unwrap();
        invalidate_path_cache();
        let line6 = format!("Folder at {} is ready.", paren_dir.display());
        let spans6 = detect_local_paths_in_text(&line6, &[], &[], &[], false);
        assert_eq!(
            spans6.len(),
            1,
            "expected 1 span in {line6:?}, got {spans6:?}"
        );
        assert_eq!(spans6[0].resolved, paren_dir);

        // 7. Multi-byte UTF-8 prose (em-dash `—`, arrows `→`, quotes `“”`, emoji `🚀`) must never panic
        let utf8_prose = "Verdict: caught on day one — no sign of data theft → “clean” 🚀 and check notes.md — done.";
        let spans7 =
            detect_local_paths_in_text(utf8_prose, &[], &[], std::slice::from_ref(&tmp), true);
        assert!(
            spans7.iter().any(|s| s.resolved == simple),
            "expected notes.md in multi-byte UTF-8 text, got {spans7:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_reveal_target_handles_existing_file_dir_and_missing_parent() {
        let tmp =
            std::env::temp_dir().join(format!("gestu_reveal_fallback_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let sub_dir = tmp.join("sub");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let existing_file = sub_dir.join("notes.txt");
        std::fs::write(&existing_file, b"hello").unwrap();

        let (file_target, file_exact) = resolve_reveal_target(&existing_file);
        assert!(file_exact);
        assert_eq!(file_target, existing_file);

        let (dir_target, dir_exact) = resolve_reveal_target(&sub_dir);
        assert!(dir_exact);
        assert_eq!(dir_target, sub_dir);

        let missing = sub_dir.join("deleted_file.txt");
        let (missing_target, missing_exact) = resolve_reveal_target(&missing);
        assert!(!missing_exact);
        assert_eq!(missing_target, sub_dir);

        let deeply_missing = sub_dir.join("no_such_dir").join("gone.txt");
        let (deep_target, deep_exact) = resolve_reveal_target(&deeply_missing);
        assert!(!deep_exact);
        assert_eq!(deep_target, sub_dir);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
