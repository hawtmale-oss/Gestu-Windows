use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

use crate::powershell::encode_powershell_utf16le;
use crate::registry::AttachToJobFn;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const BEGIN_PATCH: &str = "*** Begin Patch";
const END_PATCH: &str = "*** End Patch";
const EOF_MARKER: &str = "*** End of File";
const MOVE_PREFIX: &str = "*** Move to: ";
const ADD_PREFIX: &str = "*** Add File: ";
const DELETE_PREFIX: &str = "*** Delete File: ";
const UPDATE_PREFIX: &str = "*** Update File: ";

const MAX_SESSION_OUTPUT_CHARS: usize = 32_000;

/// Bound each read even if a tool writes a huge line (minified JSON, logs,
/// Console.Write). Consume all bytes and keep both ends of the response.
async fn read_session_output<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    marker: &str,
) -> Result<(String, i32, bool), String> {
    use tokio::io::AsyncReadExt;
    let mut buffer = Vec::with_capacity(8192);
    let mut head = Vec::new();
    let mut tail = VecDeque::new();
    let mut total = 0usize;
    let mut at_start = true;
    loop {
        buffer.clear();
        let n = (&mut *reader)
            .take(8192)
            .read_until(b'\n', &mut buffer)
            .await
            .map_err(|e| format!("Failed reading persistent PowerShell stdout: {e}"))?;
        if n == 0 {
            return Err("Persistent PowerShell session exited unexpectedly".into());
        }
        if at_start && let Some(bytes) = buffer.strip_prefix(marker.as_bytes()) {
            let code = String::from_utf8_lossy(bytes)
                .trim()
                .parse::<i32>()
                .map_err(|_| "Invalid PowerShell completion code".to_string())?;
            let truncated = total > head.len() + tail.len();
            if truncated {
                head.extend_from_slice(b"\n[... middle of output omitted ...]\n");
            }
            head.extend(tail);
            let text = String::from_utf8_lossy(&head);
            return Ok((text.trim_end_matches(['\r', '\n']).into(), code, truncated));
        }
        at_start = buffer.ends_with(b"\n");
        total = total.saturating_add(n);
        let take = (MAX_SESSION_OUTPUT_CHARS / 4 - head.len()).min(n);
        head.extend_from_slice(&buffer[..take]);
        tail.extend(buffer[take..].iter().copied());
        tail.drain(..tail.len().saturating_sub(MAX_SESSION_OUTPUT_CHARS * 3 / 4));
    }
}
const MAX_JOB_LOG_LINES: usize = 500;
const MAX_INSTRUCTION_FILE_BYTES: u64 = 32 * 1024;

// --- 1. Codex-Style Multi-File `apply_patch` Parser & Applier ---

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PatchError {
    #[error("Invalid patch at line {line_number}: {reason}")]
    Parse { line_number: usize, reason: String },

    #[error("Failed to apply patch to '{path}' (line {line_number}): {reason}")]
    Apply {
        path: String,
        line_number: usize,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchHunk {
    pub line_number: usize,
    pub context: Option<String>,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
    pub is_end_of_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOperation {
    Add {
        path: String,
        line_number: usize,
        content: String,
    },
    Delete {
        path: String,
        line_number: usize,
    },
    Update {
        path: String,
        line_number: usize,
        move_to: Option<String>,
        hunks: Vec<PatchHunk>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchSummary {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub moved: Vec<(String, String)>,
    pub deleted: Vec<String>,
}

struct InputLine {
    text: String,
    number: usize,
}

pub fn parse_patch(patch: &str) -> Result<Vec<PatchOperation>, PatchError> {
    let lines = extract_patch_lines(patch)?;
    let mut operations: Vec<PatchOperation> = Vec::new();
    let mut ended = false;
    let last_idx = lines.len() - 1;

    for (idx, line) in lines.iter().enumerate().skip(1) {
        let is_last = idx == last_idx;
        let is_in_update = matches!(operations.last(), Some(PatchOperation::Update { .. }));
        let header = if is_in_update && !is_last {
            line.text.trim_end()
        } else {
            line.text.trim()
        };

        if ended && !is_last {
            if !line.text.trim().is_empty() {
                return Err(PatchError::Parse {
                    line_number: line.number,
                    reason: format!("Unexpected content after '{END_PATCH}'"),
                });
            }
            continue;
        }

        if header == END_PATCH {
            ensure_update_complete(operations.last(), line.number)?;
            ended = true;
        } else if let Some(path) = header.strip_prefix(ADD_PREFIX) {
            ensure_update_complete(operations.last(), line.number)?;
            let clean = path.trim();
            if clean.is_empty() {
                return Err(PatchError::Parse {
                    line_number: line.number,
                    reason: "Add File header is missing a path".into(),
                });
            }
            operations.push(PatchOperation::Add {
                path: clean.to_string(),
                line_number: line.number,
                content: String::new(),
            });
        } else if let Some(path) = header.strip_prefix(DELETE_PREFIX) {
            ensure_update_complete(operations.last(), line.number)?;
            let clean = path.trim();
            if clean.is_empty() {
                return Err(PatchError::Parse {
                    line_number: line.number,
                    reason: "Delete File header is missing a path".into(),
                });
            }
            operations.push(PatchOperation::Delete {
                path: clean.to_string(),
                line_number: line.number,
            });
        } else if let Some(path) = header.strip_prefix(UPDATE_PREFIX) {
            ensure_update_complete(operations.last(), line.number)?;
            let clean = path.trim();
            if clean.is_empty() {
                return Err(PatchError::Parse {
                    line_number: line.number,
                    reason: "Update File header is missing a path".into(),
                });
            }
            operations.push(PatchOperation::Update {
                path: clean.to_string(),
                line_number: line.number,
                move_to: None,
                hunks: Vec::new(),
            });
        } else if let Some(PatchOperation::Add { content, .. }) = operations.last_mut()
            && let Some(added_line) = line.text.strip_prefix('+')
        {
            content.push_str(added_line);
            content.push('\n');
        } else if let Some(PatchOperation::Update { move_to, hunks, .. }) = operations.last_mut() {
            read_update_line(move_to, hunks, line)?;
        } else {
            return Err(PatchError::Parse {
                line_number: line.number,
                reason: "Expected an Add File, Delete File, or Update File header; added content must start with +".into(),
            });
        }
    }

    Ok(operations)
}

fn ensure_update_complete(
    op: Option<&PatchOperation>,
    line_number: usize,
) -> Result<(), PatchError> {
    if let Some(PatchOperation::Update {
        path,
        line_number: op_line,
        hunks,
        ..
    }) = op
    {
        let Some(last) = hunks.last() else {
            return Err(PatchError::Parse {
                line_number: *op_line,
                reason: format!("Update for '{path}' requires at least one hunk"),
            });
        };
        if last.old_lines.is_empty() && last.new_lines.is_empty() {
            return Err(PatchError::Parse {
                line_number,
                reason: "Update hunk must contain context, added, or removed lines".into(),
            });
        }
    }
    Ok(())
}

fn extract_patch_lines(patch: &str) -> Result<Vec<InputLine>, PatchError> {
    let raw = patch.trim();
    if raw.is_empty() {
        return Err(PatchError::Parse {
            line_number: 1,
            reason: "Patch is empty".into(),
        });
    }
    let leading_newlines = patch
        .chars()
        .take_while(|c| c.is_whitespace())
        .filter(|&c| c == '\n')
        .count();

    let mut lines: Vec<InputLine> = raw
        .split('\n')
        .enumerate()
        .map(|(idx, text)| InputLine {
            text: text.trim_end_matches('\r').to_string(),
            number: leading_newlines + idx + 1,
        })
        .collect();

    if lines.len() >= 4
        && matches!(lines[0].text.as_str(), "<<EOF" | "<<'EOF'" | "<<\"EOF\"")
        && lines[lines.len() - 1].text.ends_with("EOF")
    {
        lines = lines[1..lines.len() - 1].to_vec();
    }

    if lines[0].text.trim() != BEGIN_PATCH {
        return Err(PatchError::Parse {
            line_number: lines[0].number,
            reason: format!("Expected '{BEGIN_PATCH}'"),
        });
    }
    if lines[lines.len() - 1].text.trim() != END_PATCH {
        return Err(PatchError::Parse {
            line_number: lines[lines.len() - 1].number,
            reason: format!("Expected '{END_PATCH}'"),
        });
    }
    Ok(lines)
}

impl Clone for InputLine {
    fn clone(&self) -> Self {
        Self {
            text: self.text.clone(),
            number: self.number,
        }
    }
}

fn read_update_line(
    move_to: &mut Option<String>,
    hunks: &mut Vec<PatchHunk>,
    line: &InputLine,
) -> Result<(), PatchError> {
    let text = line.text.trim_end();
    let is_marker = text == "@@" || text.starts_with("@@ ");

    if hunks.last().is_some_and(|h| h.is_end_of_file) {
        if text.is_empty() {
            return Ok(());
        }
        if !is_marker {
            return Err(PatchError::Parse {
                line_number: line.number,
                reason: format!("Expected '@@' after '{EOF_MARKER}'"),
            });
        }
    }

    if hunks.is_empty()
        && move_to.is_none()
        && let Some(dest) = text.strip_prefix(MOVE_PREFIX)
    {
        let clean = dest.trim();
        if clean.is_empty() {
            return Err(PatchError::Parse {
                line_number: line.number,
                reason: "Move to header is missing destination path".into(),
            });
        }
        *move_to = Some(clean.to_string());
        return Ok(());
    }

    if is_marker {
        if let Some(prev) = hunks.last()
            && prev.old_lines.is_empty()
            && prev.new_lines.is_empty()
        {
            return Err(PatchError::Parse {
                line_number: line.number,
                reason: "Update hunk must contain context, added, or removed lines".into(),
            });
        }
        let ctx = text.strip_prefix("@@ ").map(str::to_string);
        hunks.push(PatchHunk {
            line_number: line.number,
            context: ctx,
            old_lines: Vec::new(),
            new_lines: Vec::new(),
            is_end_of_file: false,
        });
        return Ok(());
    }

    if text == EOF_MARKER {
        if let Some(prev) = hunks.last_mut() {
            if prev.old_lines.is_empty() && prev.new_lines.is_empty() {
                return Err(PatchError::Parse {
                    line_number: line.number,
                    reason: "Update hunk must contain context, added, or removed lines".into(),
                });
            }
            prev.is_end_of_file = true;
        }
        return Ok(());
    }

    let first_ch = line.text.chars().next();
    if !line.text.is_empty() && !matches!(first_ch, Some(' ' | '+' | '-')) {
        return Err(PatchError::Parse {
            line_number: line.number,
            reason: "Expected context (' '), added ('+'), removed ('-') line, or '@@'".into(),
        });
    }

    if hunks.is_empty() {
        hunks.push(PatchHunk {
            line_number: line.number,
            context: None,
            old_lines: Vec::new(),
            new_lines: Vec::new(),
            is_end_of_file: false,
        });
    }
    let hunk = hunks.last_mut().expect("hunk exists");
    let content = if line.text.is_empty() {
        String::new()
    } else {
        line.text[1..].to_string()
    };

    match first_ch {
        Some('+') => hunk.new_lines.push(content),
        Some('-') => hunk.old_lines.push(content),
        _ => {
            hunk.old_lines.push(content.clone());
            hunk.new_lines.push(content);
        }
    }
    Ok(())
}

/// Applies all `hunks` to `original_content` (preserving CRLF vs LF) using 3-tier matching:
/// exact match -> right-trimmed whitespace match -> trimmed match.
pub fn apply_update_hunks(
    path: &str,
    original_content: &str,
    hunks: &[PatchHunk],
) -> Result<String, PatchError> {
    let uses_crlf = original_content.contains("\r\n");
    let normalized = original_content.replace("\r\n", "\n");
    let had_trailing_newline = normalized.ends_with('\n');
    let mut lines: Vec<String> = if normalized.is_empty() {
        Vec::new()
    } else {
        normalized
            .strip_suffix('\n')
            .unwrap_or(&normalized)
            .split('\n')
            .map(str::to_string)
            .collect()
    };

    let mut search_start = 0usize;
    for hunk in hunks {
        if let Some(ctx) = &hunk.context
            && let Some(ctx_idx) =
                find_line_sequence(&lines, std::slice::from_ref(ctx), search_start, false)
        {
            search_start = ctx_idx;
        }
        if hunk.old_lines.is_empty() {
            let insert_at = if hunk.is_end_of_file {
                lines.len()
            } else {
                search_start.min(lines.len())
            };
            lines.splice(insert_at..insert_at, hunk.new_lines.iter().cloned());
            search_start = insert_at + hunk.new_lines.len();
            continue;
        }

        let match_idx =
            find_line_sequence(&lines, &hunk.old_lines, search_start, hunk.is_end_of_file)
                .or_else(|| find_line_sequence(&lines, &hunk.old_lines, 0, hunk.is_end_of_file));
        let Some(idx) = match_idx else {
            let preview = hunk
                .old_lines
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ");
            return Err(PatchError::Apply {
                path: path.to_string(),
                line_number: hunk.line_number,
                reason: format!("Could not find matching lines for hunk starting with: {preview}"),
            });
        };

        lines.splice(
            idx..idx + hunk.old_lines.len(),
            hunk.new_lines.iter().cloned(),
        );
        search_start = idx + hunk.new_lines.len();
    }

    let mut joined = lines.join("\n");
    if had_trailing_newline || !lines.is_empty() {
        joined.push('\n');
    }
    if uses_crlf {
        Ok(joined.replace('\n', "\r\n"))
    } else {
        Ok(joined)
    }
}

fn normalize_unicode_punct(s: &str) -> String {
    s.trim()
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
            | '\u{2212}' => '-',
            '\u{00A0}' | '\u{2002}' | '\u{2003}' | '\u{2009}' => ' ',
            other => other,
        })
        .collect()
}

fn find_line_sequence(
    haystack: &[String],
    needle: &[String],
    start_index: usize,
    eof: bool,
) -> Option<usize> {
    if needle.is_empty() {
        return Some(start_index.min(haystack.len()));
    }
    if needle.len() > haystack.len() {
        return None;
    }
    let max_start = haystack.len() - needle.len();
    let start = if eof {
        max_start
    } else {
        start_index.min(max_start)
    };

    // Pass 1: exact match
    for i in start..=max_start {
        if matches_at(haystack, needle, i, |a, b| a == b) {
            return Some(i);
        }
    }
    // Pass 2: trim_end match
    for i in start..=max_start {
        if matches_at(haystack, needle, i, |a, b| a.trim_end() == b.trim_end()) {
            return Some(i);
        }
    }
    // Pass 3: trim match
    if let Some(found) =
        (start..=max_start).find(|&i| matches_at(haystack, needle, i, |a, b| a.trim() == b.trim()))
    {
        return Some(found);
    }
    // Pass 4: Unicode punctuation / smart-quote / dash normalization (Codex parity)
    (start..=max_start).find(|&i| {
        matches_at(haystack, needle, i, |a, b| {
            normalize_unicode_punct(a) == normalize_unicode_punct(b)
        })
    })
}

fn matches_at<F>(haystack: &[String], needle: &[String], offset: usize, eq: F) -> bool
where
    F: Fn(&str, &str) -> bool,
{
    needle
        .iter()
        .enumerate()
        .all(|(j, expected)| eq(&haystack[offset + j], expected))
}

/// Applies a parsed multi-file patch safely inside `root_dir`, enforcing path containment and
/// optional read-before-edit SHA-256 verification via `tracker`.
/// Applies a parsed multi-file patch **atomically** (two-phase: validate and stage every
/// operation in memory before mutating a single file on disk) safely inside `root_dir`,
/// enforcing path containment and optional read-before-edit SHA-256 verification via `tracker`.
pub fn apply_patch_to_dir(
    root_dir: &Path,
    patch: &str,
    tracker: Option<&FileObservationTracker>,
) -> Result<PatchSummary, PatchError> {
    let ops = parse_patch(patch)?;
    let root_canon = fs::canonicalize(root_dir).map_err(|e| PatchError::Apply {
        path: root_dir.display().to_string(),
        line_number: 1,
        reason: format!("Invalid workspace root: {e}"),
    })?;

    enum StagedWrite {
        Write { target: PathBuf, bytes: Vec<u8> },
        Delete { target: PathBuf },
    }

    // Virtual filesystem overlay for Phase 1 so sequential ops on the same file work cleanly
    // while zero disk mutations happen until EVERY hunk and containment check passes.
    let mut virtual_fs: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut planned: Vec<StagedWrite> = Vec::new();
    let mut summary = PatchSummary {
        added: Vec::new(),
        updated: Vec::new(),
        moved: Vec::new(),
        deleted: Vec::new(),
    };

    let virtual_exists = |vfs: &HashMap<PathBuf, Option<String>>, p: &PathBuf| -> bool {
        match vfs.get(p) {
            Some(Some(_)) => true,
            Some(None) => false,
            None => p.is_file(),
        }
    };

    for op in ops {
        match op {
            PatchOperation::Add {
                path,
                line_number,
                content,
            } => {
                let target = resolve_contained_path(&root_canon, &path, line_number)?;
                if virtual_exists(&virtual_fs, &target)
                    || (!virtual_fs.contains_key(&target) && target.exists())
                {
                    return Err(PatchError::Apply {
                        path,
                        line_number,
                        reason: "File already exists".into(),
                    });
                }
                virtual_fs.insert(target.clone(), Some(content.clone()));
                planned.push(StagedWrite::Write {
                    target,
                    bytes: content.into_bytes(),
                });
                summary.added.push(path);
            }
            PatchOperation::Delete { path, line_number } => {
                let target = resolve_contained_path(&root_canon, &path, line_number)?;
                if !virtual_exists(&virtual_fs, &target) {
                    return Err(PatchError::Apply {
                        path,
                        line_number,
                        reason: "File does not exist".into(),
                    });
                }
                if !virtual_fs.contains_key(&target)
                    && let Some(t) = tracker
                    && let Err(reason) = t.verify_unchanged(&target)
                {
                    return Err(PatchError::Apply {
                        path,
                        line_number,
                        reason,
                    });
                }
                virtual_fs.insert(target.clone(), None);
                planned.push(StagedWrite::Delete { target });
                summary.deleted.push(path);
            }
            PatchOperation::Update {
                path,
                line_number,
                move_to,
                hunks,
            } => {
                let src = resolve_contained_path(&root_canon, &path, line_number)?;
                let original = if let Some(entry) = virtual_fs.get(&src) {
                    match entry {
                        Some(s) => s.clone(),
                        None => {
                            return Err(PatchError::Apply {
                                path,
                                line_number,
                                reason: "File does not exist".into(),
                            });
                        }
                    }
                } else {
                    if !src.is_file() {
                        return Err(PatchError::Apply {
                            path,
                            line_number,
                            reason: "File does not exist".into(),
                        });
                    }
                    if let Some(t) = tracker
                        && let Err(reason) = t.verify_unchanged(&src)
                    {
                        return Err(PatchError::Apply {
                            path,
                            line_number,
                            reason,
                        });
                    }
                    fs::read_to_string(&src).map_err(|e| PatchError::Apply {
                        path: path.clone(),
                        line_number,
                        reason: format!("Failed reading file: {e}"),
                    })?
                };
                let updated = apply_update_hunks(&path, &original, &hunks)?;
                if let Some(dest_rel) = move_to {
                    let dst = resolve_contained_path(&root_canon, &dest_rel, line_number)?;
                    if dst != src {
                        virtual_fs.insert(src.clone(), None);
                        planned.push(StagedWrite::Delete { target: src });
                    }
                    virtual_fs.insert(dst.clone(), Some(updated.clone()));
                    planned.push(StagedWrite::Write {
                        target: dst,
                        bytes: updated.into_bytes(),
                    });
                    summary.moved.push((path, dest_rel));
                } else {
                    virtual_fs.insert(src.clone(), Some(updated.clone()));
                    planned.push(StagedWrite::Write {
                        target: src,
                        bytes: updated.into_bytes(),
                    });
                    summary.updated.push(path);
                }
            }
        }
    }

    // Phase 2: commit staged writes with best-effort rollback if an OS I/O error occurs mid-commit.
    let mut backups: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for action in planned {
        let target_path = match &action {
            StagedWrite::Write { target, .. } | StagedWrite::Delete { target } => target.clone(),
        };
        let prev = fs::read(&target_path).ok();
        let res = match action {
            StagedWrite::Write { target, bytes } => (|| -> Result<(), String> {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Failed creating parent dir: {e}"))?;
                }
                fs::write(&target, &bytes).map_err(|e| format!("Failed writing file: {e}"))?;
                if let Some(t) = tracker {
                    t.observe_bytes(&target, &bytes);
                }
                Ok(())
            })(),
            StagedWrite::Delete { target } => (|| -> Result<(), String> {
                if target.exists() {
                    fs::remove_file(&target).map_err(|e| format!("Failed deleting file: {e}"))?;
                }
                if let Some(t) = tracker {
                    t.forget(&target);
                }
                Ok(())
            })(),
        };
        if let Err(reason) = res {
            for (orig_path, orig_bytes) in backups.into_iter().rev() {
                match orig_bytes {
                    Some(b) => {
                        let _ = fs::write(&orig_path, &b);
                    }
                    None => {
                        let _ = fs::remove_file(&orig_path);
                    }
                }
            }
            return Err(PatchError::Apply {
                path: target_path.display().to_string(),
                line_number: 1,
                reason,
            });
        }
        backups.push((target_path, prev));
    }

    Ok(summary)
}

fn resolve_contained_path(
    root_canon: &Path,
    rel: &str,
    line_number: usize,
) -> Result<PathBuf, PatchError> {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return Err(PatchError::Apply {
            path: rel.to_string(),
            line_number,
            reason: "Path is empty".into(),
        });
    }
    let norm_slashes = trimmed.replace('/', "\\");
    if norm_slashes.starts_with("\\\\") || norm_slashes.starts_with("\\??\\") {
        return Err(PatchError::Apply {
            path: rel.to_string(),
            line_number,
            reason: "UNC or Windows device paths are not permitted".into(),
        });
    }
    let candidate = Path::new(trimmed);
    let combined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root_canon.join(candidate)
    };

    let mut clean = PathBuf::new();
    for comp in combined.components() {
        match comp {
            Component::Prefix(p) => clean.push(p.as_os_str()),
            Component::RootDir => clean.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !clean.pop() {
                    return Err(PatchError::Apply {
                        path: rel.to_string(),
                        line_number,
                        reason: "Path traverses above filesystem root".into(),
                    });
                }
            }
            Component::Normal(s) => clean.push(s),
        }
    }

    let root_key = canonical_path_key(root_canon);
    let clean_key = canonical_path_key(&clean);
    let prefix = format!(
        "{}{}",
        root_key.trim_end_matches(['\\', '/']),
        std::path::MAIN_SEPARATOR
    );
    if clean_key != root_key && !clean_key.starts_with(&prefix) {
        return Err(PatchError::Apply {
            path: rel.to_string(),
            line_number,
            reason: "Path escapes workspace root".into(),
        });
    }

    // Symlink check (scoped_fs::realish parity): walk the non-existent tail
    // component by component, canonicalize the nearest existing ancestor,
    // and reject the path if ANY tail component is a symlink/junction
    // visible to symlink_metadata — including DANGLING intermediate links
    // (a junction whose target does not exist reports exists()==false just
    // like a missing dir, so checking only the leaf lets create_dir_all +
    // fs::write create/traverse through it outside the root). Existing
    // (non-dangling) symlinks terminate the walk: they are canonicalized
    // below and subject to the same containment check, preserving the
    // existing policy for in-root links.
    let mut ancestor = clean.clone();
    while !ancestor.exists() {
        if let Ok(meta) = fs::symlink_metadata(&ancestor)
            && meta.file_type().is_symlink()
        {
            return Err(PatchError::Apply {
                path: rel.to_string(),
                line_number,
                reason: "Dangling symlink not allowed".into(),
            });
        }
        if !ancestor.pop() {
            break;
        }
    }
    if let Ok(canon) = fs::canonicalize(&ancestor) {
        let ck = canonical_path_key(&canon);
        if ck != root_key && !ck.starts_with(&prefix) {
            return Err(PatchError::Apply {
                path: rel.to_string(),
                line_number,
                reason: "Symlink resolves outside workspace root".into(),
            });
        }
        if ancestor == clean {
            return Ok(canon);
        }
    }

    Ok(clean)
}

fn canonical_path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if cfg!(windows) {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_string()
    }
}

// --- 2. Read-Before-Edit SHA-256 Observation Tracker ---

#[derive(Default)]
pub struct FileObservationTracker {
    hashes: Mutex<HashMap<String, String>>,
}

impl FileObservationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hex::encode(hasher.finalize())
    }

    fn key_for(path: &Path) -> String {
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        canonical_path_key(&resolved)
    }

    pub fn observe_file(&self, path: &Path) -> Result<String, String> {
        let bytes = fs::read(path)
            .map_err(|e| format!("Failed reading '{}' to record SHA-256: {e}", path.display()))?;
        Ok(self.observe_bytes(path, &bytes))
    }

    pub fn observe_bytes(&self, path: &Path, bytes: &[u8]) -> String {
        let digest = Self::sha256_hex(bytes);
        let key = Self::key_for(path);
        self.hashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, digest.clone());
        digest
    }

    pub fn verify_unchanged(&self, path: &Path) -> Result<(), String> {
        let key = Self::key_for(path);
        let expected = {
            let guard = self.hashes.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&key).cloned()
        };
        let Some(expected_hash) = expected else {
            return Err(format!(
                "Read-before-edit guard: '{}' must be read before editing or deleting.",
                path.display()
            ));
        };
        let current_bytes = fs::read(path)
            .map_err(|e| format!("Failed reading '{}' for SHA-256 check: {e}", path.display()))?;
        let current_hash = Self::sha256_hex(&current_bytes);
        if current_hash != expected_hash {
            return Err(format!(
                "Stale file content: '{}' changed on disk since last read (re-read before editing).",
                path.display()
            ));
        }
        Ok(())
    }

    pub fn is_observed(&self, path: &Path) -> bool {
        let key = Self::key_for(path);
        self.hashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key)
    }

    pub fn forget(&self, path: &Path) {
        let key = Self::key_for(path);
        self.hashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }
}

// --- 3. Persistent PowerShell Session ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellCommandResult {
    pub success: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

struct PersistentPsInner {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Persistent PowerShell session preserving runspace variables, working directory, and functions
/// across calls. Launched with `-NoLogo -NoProfile -NonInteractive -InputFormat None
/// -ExecutionPolicy Bypass -EncodedCommand`, `CREATE_NO_WINDOW`, `kill_on_drop(true)`, and
/// optional `WindowsJobObject` attachment.
pub struct PersistentPowerShellSession {
    io: tokio::sync::Mutex<Option<PersistentPsInner>>,
    child: Arc<Mutex<Option<Child>>>,
    child_pid: Option<u32>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
    next_seq: AtomicU64,
}

impl PersistentPowerShellSession {
    pub async fn start(
        working_dir: &Path,
        attach_child_pid: Option<&AttachToJobFn>,
    ) -> Result<Self, String> {
        let _ = fs::create_dir_all(working_dir);
        let loop_script = build_persistent_ps_loop_script();
        let encoded = encode_powershell_utf16le(loop_script);

        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "None",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ])
        .current_dir(working_dir)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn persistent powershell.exe: {e}"))?;
        let child_pid = child.id();
        if let Some(pid) = child_pid
            && let Some(attach) = attach_child_pid
        {
            attach(pid);
        }

        let stdin = child.stdin.take().ok_or("Missing persistent PS stdin")?;
        let stdout = child.stdout.take().ok_or("Missing persistent PS stdout")?;
        let stderr = child.stderr.take().ok_or("Missing persistent PS stderr")?;

        let stderr_ring: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(200)));
        let ring_bg = stderr_ring.clone();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut ring = ring_bg.lock().unwrap_or_else(|e| e.into_inner());
                if ring.len() >= 200 {
                    ring.pop_front();
                }
                ring.push_back(line);
            }
        });

        Ok(Self {
            io: tokio::sync::Mutex::new(Some(PersistentPsInner {
                stdin,
                stdout: BufReader::new(stdout),
            })),
            child: Arc::new(Mutex::new(Some(child))),
            child_pid,
            stderr_ring,
            stderr_task: Mutex::new(Some(stderr_task)),
            next_seq: AtomicU64::new(1),
        })
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    pub async fn run(
        &self,
        command: &str,
        timeout: Duration,
    ) -> Result<ShellCommandResult, String> {
        let mut io_guard = self.io.lock().await;
        let Some(inner) = io_guard.as_mut() else {
            return Err("Persistent PowerShell session is closed".to_string());
        };

        // Drain any stale stderr from prior runs.
        {
            self.stderr_ring
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }

        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let nonce = format!("{seq}_{}", uuid::Uuid::new_v4().simple());
        let marker_prefix = format!("__GESTU_DONE_{nonce}__:");
        let b64 = BASE64.encode(command.as_bytes());
        let wire = format!("{nonce} {b64}\n");

        inner
            .stdin
            .write_all(wire.as_bytes())
            .await
            .map_err(|e| format!("Failed writing to persistent PowerShell: {e}"))?;
        inner
            .stdin
            .flush()
            .await
            .map_err(|e| format!("Failed flushing persistent PowerShell stdin: {e}"))?;

        let read_res = tokio::time::timeout(
            timeout,
            read_session_output(&mut inner.stdout, &marker_prefix),
        )
        .await;

        match read_res {
            Ok(Ok((stdout, exit_code, truncated))) => {
                // Brief yield so any final stderr lines flushed right before marker land in the ring.
                tokio::task::yield_now().await;
                let stderr = {
                    let mut ring = self.stderr_ring.lock().unwrap_or_else(|e| e.into_inner());
                    ring.drain(..).collect::<Vec<_>>().join("\n")
                };
                Ok(ShellCommandResult {
                    success: exit_code == 0,
                    exit_code,
                    stdout: stdout.trim_end_matches(['\r', '\n']).to_string(),
                    stderr,
                    truncated,
                })
            }
            Ok(Err(e)) => {
                *io_guard = None;
                self.kill_child_sync();
                Err(e)
            }
            Err(_) => {
                *io_guard = None;
                self.kill_child_sync();
                Err(format!(
                    "Persistent PowerShell command timed out after {}s",
                    timeout.as_secs()
                ))
            }
        }
    }

    pub async fn close(&self) {
        let mut io_guard = self.io.lock().await;
        *io_guard = None;
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut c) = child {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
        if let Some(t) = self
            .stderr_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            t.abort();
        }
    }

    fn kill_child_sync(&self) {
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.start_kill();
        }
        if let Some(t) = self
            .stderr_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            t.abort();
        }
    }
}

impl Drop for PersistentPowerShellSession {
    fn drop(&mut self) {
        self.kill_child_sync();
    }
}

fn build_persistent_ps_loop_script() -> &'static str {
    "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; \
     [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
     while ($true) { \
       $raw = [Console]::In.ReadLine(); \
       if ($null -eq $raw) { break } \
       $sep = $raw.IndexOf(' '); \
       if ($sep -le 0) { continue } \
       $nonce = $raw.Substring(0, $sep); \
       $b64 = $raw.Substring($sep + 1); \
       $cmd = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String($b64)); \
       $global:LASTEXITCODE = 0; \
       $code = 0; \
       try { \
         Invoke-Expression $cmd | Out-String -Stream | ForEach-Object { [Console]::Out.WriteLine($_) }; \
         if ($null -ne $global:LASTEXITCODE -and $global:LASTEXITCODE -ne 0) { $code = [int]$global:LASTEXITCODE } \
         elseif (-not $?) { $code = 1 } \
       } catch { \
         [Console]::Error.WriteLine($_.Exception.Message); \
         $code = 1; \
       } \
       [Console]::Error.Flush(); \
       [Console]::Out.WriteLine(); \
       [Console]::Out.WriteLine('__GESTU_DONE_' + $nonce + '__:' + $code); \
       [Console]::Out.Flush(); \
     }"
}

// --- 4. Background PowerShell Job Registry ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSummary {
    pub id: String,
    pub command: String,
    pub pid: Option<u32>,
    pub running: bool,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobOutput {
    pub id: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub stdout: Vec<String>,
    pub stderr: Vec<String>,
}

struct BackgroundJobEntry {
    id: String,
    command: String,
    owner_conversation_id: Option<String>,
    pid: Option<u32>,
    child: Arc<Mutex<Option<Child>>>,
    #[cfg(windows)]
    sandbox_job: Mutex<Option<crate::win_sandbox::imp::OwnedJob>>,
    #[cfg(windows)]
    sandbox_proc: Mutex<Option<crate::win_sandbox::imp::OwnedHandle>>,
    #[cfg(windows)]
    _sandbox_ephemeral: Mutex<Option<crate::win_sandbox::imp::EphemeralDir>>,
    running: Arc<AtomicBool>,
    exit_code: Arc<AtomicI32>,
    has_exit_code: Arc<AtomicBool>,
    stdout: Arc<Mutex<VecDeque<String>>>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl BackgroundJobEntry {
    fn kill_sync(&self) {
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.start_kill();
        }
        #[cfg(windows)]
        {
            if let Some(job) = self
                .sandbox_job
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                job.terminate_all_pub();
            }
            let _ = self
                .sandbox_proc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
        }
        self.running.store(false, Ordering::SeqCst);
        for t in self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            t.abort();
        }
    }

    fn visible_to(&self, caller_conv: Option<&str>) -> bool {
        match (self.owner_conversation_id.as_deref(), caller_conv) {
            (None, _) => true,
            (Some(owner), Some(caller)) => owner == caller,
            (Some(_), None) => false,
        }
    }
}

#[derive(Default)]
pub struct BackgroundJobRegistry {
    jobs: Mutex<HashMap<String, Arc<BackgroundJobEntry>>>,
    next_id: AtomicU64,
}

impl BackgroundJobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(
        &self,
        command: &str,
        cwd: &Path,
        attach_child_pid: Option<&AttachToJobFn>,
    ) -> Result<JobSummary, String> {
        self.start_scoped(
            command,
            cwd,
            attach_child_pid,
            crate::win_sandbox::SandboxMode::Off,
            false,
            None,
        )
    }

    pub fn start_scoped(
        &self,
        command: &str,
        cwd: &Path,
        attach_child_pid: Option<&AttachToJobFn>,
        sandbox_mode: crate::win_sandbox::SandboxMode,
        allow_network: bool,
        owner_conversation_id: Option<String>,
    ) -> Result<JobSummary, String> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err("Background job command is required".to_string());
        }
        let _ = fs::create_dir_all(cwd);
        let encoded = encode_powershell_utf16le(trimmed);

        #[cfg(windows)]
        if sandbox_mode != crate::win_sandbox::SandboxMode::Off {
            let extra_env = std::collections::BTreeMap::new();
            let spawned = crate::win_sandbox::imp::spawn_sandboxed_powershell(
                &encoded,
                cwd,
                &extra_env,
                sandbox_mode,
                allow_network,
            )?;
            let (proc_guard, job, out_file, err_file, ephemeral_dir, pid_u32, _) =
                spawned.into_stdout_stderr_files();
            if let Some(attach) = attach_child_pid {
                attach(pid_u32);
            }
            let id = format!("job-{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
            let running = Arc::new(AtomicBool::new(true));
            let exit_code = Arc::new(AtomicI32::new(0));
            let has_exit_code = Arc::new(AtomicBool::new(false));
            let stdout_ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_JOB_LOG_LINES)));
            let stderr_ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_JOB_LOG_LINES)));

            let mut tasks = Vec::new();
            let out_ring_c = stdout_ring.clone();
            tasks.push(tokio::task::spawn_blocking(move || {
                use std::io::BufRead;
                let reader = std::io::BufReader::new(out_file);
                for line in reader.lines().map_while(Result::ok) {
                    let mut g = out_ring_c.lock().unwrap_or_else(|e| e.into_inner());
                    if g.len() >= MAX_JOB_LOG_LINES {
                        g.pop_front();
                    }
                    g.push_back(line);
                }
            }));
            let err_ring_c = stderr_ring.clone();
            tasks.push(tokio::task::spawn_blocking(move || {
                use std::io::BufRead;
                let reader = std::io::BufReader::new(err_file);
                for line in reader.lines().map_while(Result::ok) {
                    let mut g = err_ring_c.lock().unwrap_or_else(|e| e.into_inner());
                    if g.len() >= MAX_JOB_LOG_LINES {
                        g.pop_front();
                    }
                    g.push_back(line);
                }
            }));

            let entry = Arc::new(BackgroundJobEntry {
                id: id.clone(),
                command: trimmed.to_string(),
                owner_conversation_id,
                pid: Some(pid_u32),
                child: Arc::new(Mutex::new(None)),
                sandbox_job: Mutex::new(Some(job)),
                sandbox_proc: Mutex::new(Some(proc_guard)),
                _sandbox_ephemeral: Mutex::new(ephemeral_dir),
                running: running.clone(),
                exit_code: exit_code.clone(),
                has_exit_code: has_exit_code.clone(),
                stdout: stdout_ring,
                stderr: stderr_ring,
                tasks: Mutex::new(tasks),
            });
            let weak_entry = Arc::downgrade(&entry);
            let watcher = tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    let Some(e) = weak_entry.upgrade() else {
                        break;
                    };
                    if !e.running.load(Ordering::SeqCst) {
                        break;
                    }
                    let done = {
                        let pg = e.sandbox_proc.lock().unwrap_or_else(|er| er.into_inner());
                        let Some(ph) = pg.as_ref() else {
                            break;
                        };
                        crate::win_sandbox::imp::poll_process_exit(ph.0)
                    };
                    if let Some(code) = done {
                        e.exit_code.store(code, Ordering::SeqCst);
                        e.has_exit_code.store(true, Ordering::SeqCst);
                        e.running.store(false, Ordering::SeqCst);
                        let _ = e.sandbox_proc.lock().unwrap_or_else(|er| er.into_inner()).take();
                        break;
                    }
                }
            });
            entry
                .tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(watcher);

            self.jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), entry);
            return Ok(JobSummary {
                id,
                command: trimmed.to_string(),
                pid: Some(pid_u32),
                running: true,
                exit_code: None,
            });
        }
        #[cfg(not(windows))]
        let _ = (sandbox_mode, allow_network);

        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ])
        .current_dir(cwd)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn background PowerShell job: {e}"))?;
        let pid = child.id();
        if let Some(p) = pid
            && let Some(attach) = attach_child_pid
        {
            attach(p);
        }

        let out_pipe = child.stdout.take();
        let err_pipe = child.stderr.take();
        let id = format!("job-{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let child_arc = Arc::new(Mutex::new(Some(child)));
        let running = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(AtomicI32::new(0));
        let has_exit_code = Arc::new(AtomicBool::new(false));
        let stdout_ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_JOB_LOG_LINES)));
        let stderr_ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_JOB_LOG_LINES)));

        let mut tasks = Vec::new();
        if let Some(out) = out_pipe {
            let ring = stdout_ring.clone();
            tasks.push(tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut g = ring.lock().unwrap_or_else(|e| e.into_inner());
                    if g.len() >= MAX_JOB_LOG_LINES {
                        g.pop_front();
                    }
                    g.push_back(line);
                }
            }));
        }
        if let Some(err) = err_pipe {
            let ring = stderr_ring.clone();
            tasks.push(tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut g = ring.lock().unwrap_or_else(|e| e.into_inner());
                    if g.len() >= MAX_JOB_LOG_LINES {
                        g.pop_front();
                    }
                    g.push_back(line);
                }
            }));
        }

        let child_wait = child_arc.clone();
        let running_wait = running.clone();
        let exit_code_wait = exit_code.clone();
        let has_code_wait = has_exit_code.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(40)).await;
                let mut guard = child_wait.lock().unwrap_or_else(|e| e.into_inner());
                let Some(c) = guard.as_mut() else {
                    running_wait.store(false, Ordering::SeqCst);
                    break;
                };
                match c.try_wait() {
                    Ok(Some(status)) => {
                        exit_code_wait.store(status.code().unwrap_or(-1), Ordering::SeqCst);
                        has_code_wait.store(true, Ordering::SeqCst);
                        running_wait.store(false, Ordering::SeqCst);
                        guard.take();
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        running_wait.store(false, Ordering::SeqCst);
                        guard.take();
                        break;
                    }
                }
            }
        }));

        let entry = Arc::new(BackgroundJobEntry {
            id: id.clone(),
            command: trimmed.to_string(),
            owner_conversation_id,
            pid,
            child: child_arc,
            #[cfg(windows)]
            sandbox_job: Mutex::new(None),
            #[cfg(windows)]
            sandbox_proc: Mutex::new(None),
            #[cfg(windows)]
            _sandbox_ephemeral: Mutex::new(None),
            running,
            exit_code,
            has_exit_code,
            stdout: stdout_ring,
            stderr: stderr_ring,
            tasks: Mutex::new(tasks),
        });
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), entry);

        Ok(JobSummary {
            id,
            command: trimmed.to_string(),
            pid,
            running: true,
            exit_code: None,
        })
    }

    pub fn list(&self) -> Vec<JobSummary> {
        self.list_for(None)
    }

    pub fn list_for(&self, caller_conv: Option<&str>) -> Vec<JobSummary> {
        let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<JobSummary> = guard
            .values()
            .filter(|j| caller_conv.is_none() || j.visible_to(caller_conv))
            .map(|j| JobSummary {
                id: j.id.clone(),
                command: j.command.clone(),
                pid: j.pid,
                running: j.running.load(Ordering::SeqCst),
                exit_code: j
                    .has_exit_code
                    .load(Ordering::SeqCst)
                    .then(|| j.exit_code.load(Ordering::SeqCst)),
            })
            .collect();
        items.sort_by(|a, b| a.id.cmp(&b.id));
        items
    }

    pub fn output(&self, job_id: &str) -> Result<JobOutput, String> {
        self.output_for(job_id, None)
    }

    pub fn output_for(&self, job_id: &str, caller_conv: Option<&str>) -> Result<JobOutput, String> {
        let entry = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(job_id)
            .cloned()
            .ok_or_else(|| format!("Background job '{job_id}' not found"))?;
        if let Some(caller) = caller_conv
            && !entry.visible_to(Some(caller))
        {
            return Err(format!(
                "Background job '{job_id}' belongs to a different conversation."
            ));
        }
        Ok(JobOutput {
            id: entry.id.clone(),
            running: entry.running.load(Ordering::SeqCst),
            exit_code: entry
                .has_exit_code
                .load(Ordering::SeqCst)
                .then(|| entry.exit_code.load(Ordering::SeqCst)),
            stdout: entry
                .stdout
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect(),
            stderr: entry
                .stderr
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect(),
        })
    }

    pub fn kill(&self, job_id: &str) -> Result<bool, String> {
        self.kill_for(job_id, None)
    }

    pub fn kill_for(&self, job_id: &str, caller_conv: Option<&str>) -> Result<bool, String> {
        let entry = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(job_id)
            .cloned()
            .ok_or_else(|| format!("Background job '{job_id}' not found"))?;
        if let Some(caller) = caller_conv
            && !entry.visible_to(Some(caller))
        {
            return Err(format!(
                "Background job '{job_id}' belongs to a different conversation."
            ));
        }
        let was_running = entry.running.load(Ordering::SeqCst);
        entry.kill_sync();
        Ok(was_running)
    }

    pub fn kill_all(&self) {
        let entries: Vec<Arc<BackgroundJobEntry>> = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for entry in entries {
            entry.kill_sync();
        }
    }
}

impl Drop for BackgroundJobRegistry {
    fn drop(&mut self) {
        self.kill_all();
    }
}

// --- 5. Structured Todo / Goal State Helpers ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessTodoItem {
    pub id: String,
    pub title: String,
    pub status: TodoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Live execution trace for Desktop Control Harness runs (optional & serde-compatible).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopHarnessTrace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_action: Option<String>,
    #[serde(default)]
    pub completed_steps: u32,
    #[serde(default)]
    pub paused_by_user: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessGoalState {
    pub goal: String,
    #[serde(default)]
    pub items: Vec<HarnessTodoItem>,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_trace: Option<DesktopHarnessTrace>,
}

impl HarnessGoalState {
    pub fn new(goal: impl Into<String>) -> Self {
        Self {
            goal: goal.into().trim().to_string(),
            items: Vec::new(),
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            desktop_trace: None,
        }
    }

    pub fn record_desktop_step(
        &mut self,
        target_window: Option<String>,
        last_action: impl Into<String>,
    ) {
        let trace = self.desktop_trace.get_or_insert_with(DesktopHarnessTrace::default);
        if let Some(win) = target_window.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            trace.target_window = Some(win);
        }
        let action = last_action.into();
        let trimmed = action.trim();
        if !trimmed.is_empty() {
            trace.last_action = Some(trimmed.to_string());
        }
        trace.completed_steps = trace.completed_steps.saturating_add(1);
        trace.paused_by_user = false;
        self.updated_at_ms = chrono::Utc::now().timestamp_millis();
    }

    pub fn mark_desktop_paused(&mut self, paused: bool) {
        let trace = self.desktop_trace.get_or_insert_with(DesktopHarnessTrace::default);
        trace.paused_by_user = paused;
        self.updated_at_ms = chrono::Utc::now().timestamp_millis();
    }

    pub fn clear_desktop_trace(&mut self) {
        self.desktop_trace = None;
        self.updated_at_ms = chrono::Utc::now().timestamp_millis();
    }

    pub fn set_goal(&mut self, goal: impl Into<String>) {
        self.goal = goal.into().trim().to_string();
        self.updated_at_ms = chrono::Utc::now().timestamp_millis();
    }

    pub fn upsert_item(&mut self, item: HarnessTodoItem) {
        if let Some(existing) = self.items.iter_mut().find(|i| i.id == item.id) {
            *existing = item;
        } else {
            self.items.push(item);
        }
        self.updated_at_ms = chrono::Utc::now().timestamp_millis();
    }

    pub fn set_status(&mut self, id: &str, status: TodoStatus, notes: Option<String>) -> bool {
        let Some(item) = self.items.iter_mut().find(|i| i.id == id) else {
            return false;
        };
        item.status = status;
        if notes.is_some() {
            item.notes = notes;
        }
        self.updated_at_ms = chrono::Utc::now().timestamp_millis();
        true
    }

    pub fn remove_item(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.id != id);
        if self.items.len() != before {
            self.updated_at_ms = chrono::Utc::now().timestamp_millis();
            true
        } else {
            false
        }
    }

    /// Returns `(completed, total)`.
    pub fn progress(&self) -> (usize, usize) {
        let done = self
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::Completed)
            .count();
        (done, self.items.len())
    }

    pub fn render_markdown(&self) -> String {
        let (done, total) = self.progress();
        let mut out = String::new();
        if !self.goal.is_empty() {
            out.push_str(&format!("### Goal: {} ({done}/{total})\n", self.goal));
        }
        for item in &self.items {
            let box_mark = match item.status {
                TodoStatus::Completed => "[x]",
                TodoStatus::InProgress => "[/]",
                TodoStatus::Blocked => "[!]",
                TodoStatus::Pending => "[ ]",
            };
            out.push_str(&format!("- {box_mark} **{}** ({})", item.title, item.id));
            if let Some(notes) = &item.notes
                && !notes.trim().is_empty()
            {
                out.push_str(&format!(" — {}", notes.trim()));
            }
            out.push('\n');
        }
        out
    }
}

// --- 6. Workspace Instruction Discovery (`GESTU.md` / `AGENTS.md` / `CLAUDE.md`) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInstruction {
    pub file_name: String,
    pub path: PathBuf,
    pub content: String,
}

pub fn discover_workspace_instructions(workspace_dir: &Path) -> Vec<WorkspaceInstruction> {
    const TOTAL_CAP_BYTES: usize = 48 * 1024;
    let mut dirs_leaf_to_root: Vec<PathBuf> = Vec::new();
    let mut cur = Some(workspace_dir.to_path_buf());
    while let Some(dir) = cur {
        if dirs_leaf_to_root.len() >= 4 {
            break;
        }
        let is_git_root = dir.join(".git").exists();
        dirs_leaf_to_root.push(dir.clone());
        if is_git_root {
            break;
        }
        cur = dir.parent().map(Path::to_path_buf);
    }
    // Root-first, leaf-last so deeper directory instructions override/specialize repo defaults.
    dirs_leaf_to_root.reverse();

    let mut seen_canon: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut total_bytes = 0usize;

    let mut try_push = |label: String, path: PathBuf| {
        if total_bytes >= TOTAL_CAP_BYTES {
            return;
        }
        let Ok(meta) = fs::metadata(&path) else {
            return;
        };
        if !meta.is_file() || meta.len() == 0 {
            return;
        }
        let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen_canon.insert(canon) {
            return;
        }
        let Ok(bytes) = fs::read(&path) else {
            return;
        };
        let remaining = TOTAL_CAP_BYTES.saturating_sub(total_bytes);
        let cap = (MAX_INSTRUCTION_FILE_BYTES as usize).min(remaining);
        let slice = if bytes.len() > cap {
            &bytes[..cap]
        } else {
            &bytes
        };
        let text = String::from_utf8_lossy(slice).trim().to_string();
        if !text.is_empty() {
            total_bytes += text.len();
            out.push(WorkspaceInstruction {
                file_name: label,
                path,
                content: text,
            });
        }
    };

    let multi_dir = dirs_leaf_to_root.len() > 1;
    for dir in &dirs_leaf_to_root {
        let is_leaf = dir == workspace_dir;
        let prefix = if multi_dir && !is_leaf {
            dir.file_name()
                .and_then(|s| s.to_str())
                .map(|s| format!("{s}/"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let candidates = [
            ("GESTU.md", dir.join("GESTU.md")),
            (
                ".gestu-harness/GESTU.md",
                dir.join(".gestu-harness").join("GESTU.md"),
            ),
            ("AGENTS.md", dir.join("AGENTS.md")),
            ("AGENTS.override.md", dir.join("AGENTS.override.md")),
            ("CLAUDE.md", dir.join("CLAUDE.md")),
            ("CLAUDE.local.md", dir.join("CLAUDE.local.md")),
            (".claude/CLAUDE.md", dir.join(".claude").join("CLAUDE.md")),
        ];
        for (label, path) in candidates {
            try_push(format!("{prefix}{label}"), path);
        }
        let rules_dir = dir.join(".claude").join("rules");
        if let Ok(rd) = fs::read_dir(&rules_dir) {
            let mut rule_files: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                })
                .collect();
            rule_files.sort();
            for rf in rule_files {
                let fname = rf.file_name().and_then(|s| s.to_str()).unwrap_or("rule.md");
                try_push(format!("{prefix}.claude/rules/{fname}"), rf);
            }
        }
    }
    out
}

pub fn render_workspace_instructions(workspace_dir: &Path) -> Option<String> {
    let docs = discover_workspace_instructions(workspace_dir);
    if docs.is_empty() {
        return None;
    }
    let sections: Vec<String> = docs
        .into_iter()
        .map(|doc| {
            format!(
                "## Workspace Instructions ({})\n{}",
                doc.file_name, doc.content
            )
        })
        .collect();
    Some(sections.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gestu-harness-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Windows-only junction helper (same `cmd /C mklink /J` pattern as
    /// dispatch.rs tests). Success requires symlink_metadata to see the
    /// reparse point — `exists()` alone would miss DANGLING links, which
    /// are exactly what these tests exercise.
    #[cfg(windows)]
    fn make_junction(link: &Path, target: &Path) -> bool {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output();
        matches!(out, Ok(o) if o.status.success())
            && fs::symlink_metadata(link)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
    }

    #[cfg(windows)]
    fn remove_junction(link: &Path) {
        // remove_dir on a junction removes the link itself, not its target.
        let _ = fs::remove_dir(link);
    }

    fn err_reason(err: &PatchError) -> &str {
        match err {
            PatchError::Apply { reason, .. } => reason,
            PatchError::Parse { reason, .. } => reason,
        }
    }

    /// Regression (S23 Major): a DANGLING intermediate junction inside the
    /// root (target does not exist) must be rejected — previously it was
    /// popped as "non-existing" and returned still containing the link,
    /// letting create_dir_all + fs::write escape through it.
    #[cfg(windows)]
    #[test]
    fn dangling_intermediate_junction_rejected() {
        let tmp = temp_root("dangling-intermediate");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        let root_canon = fs::canonicalize(&root).unwrap();
        // Target deliberately never created.
        let outside_missing = tmp.join("outside_missing");
        let link = root.join("dangling");
        if !make_junction(&link, &outside_missing) || link.exists() {
            eprintln!(
                "SKIPPED: dangling_intermediate_junction_rejected — mklink /J unavailable or junction not dangling; case NOT exercised"
            );
            remove_junction(&link);
            let _ = fs::remove_dir_all(&tmp);
            return;
        }

        let err = resolve_contained_path(&root_canon, "dangling/pwned.txt", 1).unwrap_err();
        assert!(
            err_reason(&err).contains("Dangling symlink not allowed"),
            "expected dangling-symlink rejection, got: {err:?}"
        );

        let patch = "*** Begin Patch\n*** Add File: dangling/pwned.txt\n+pwned\n*** End Patch";
        let err = apply_patch_to_dir(&root, patch, None).unwrap_err();
        assert!(
            err_reason(&err).contains("Dangling symlink not allowed"),
            "expected dangling-symlink rejection from apply_patch_to_dir, got: {err:?}"
        );
        assert!(
            !outside_missing.exists(),
            "apply_patch_to_dir created the dangling junction's target outside root"
        );

        remove_junction(&link);
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Dangling LEAF symlink/junction: previously the only covered shape;
    /// kept so the tail walk (not just a leaf check) still rejects it.
    #[cfg(windows)]
    #[test]
    fn dangling_leaf_junction_rejected() {
        let tmp = temp_root("dangling-leaf");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        let root_canon = fs::canonicalize(&root).unwrap();
        let missing_target = tmp.join("missing_target");
        let link = root.join("dangling_leaf");
        if !make_junction(&link, &missing_target) || link.exists() {
            eprintln!(
                "SKIPPED: dangling_leaf_junction_rejected — mklink /J unavailable or junction not dangling; case NOT exercised"
            );
            remove_junction(&link);
            let _ = fs::remove_dir_all(&tmp);
            return;
        }

        let err = resolve_contained_path(&root_canon, "dangling_leaf", 1).unwrap_err();
        assert!(
            err_reason(&err).contains("Dangling symlink not allowed"),
            "expected dangling-symlink rejection, got: {err:?}"
        );

        let patch = "*** Begin Patch\n*** Add File: dangling_leaf\n+pwned\n*** End Patch";
        assert!(apply_patch_to_dir(&root, patch, None).is_err());
        assert!(!missing_target.exists());

        remove_junction(&link);
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Existing (non-dangling) junction pointing INSIDE the root: current
    /// semantics allow it (canonicalized ancestor stays contained) — this
    /// fix must not change that policy.
    #[cfg(windows)]
    #[test]
    fn existing_junction_inside_root_still_ok() {
        let tmp = temp_root("junction-inside");
        let root = tmp.join("root");
        let real = root.join("real");
        fs::create_dir_all(&real).unwrap();
        let root_canon = fs::canonicalize(&root).unwrap();
        let link = root.join("link");
        if !make_junction(&link, &real) {
            eprintln!(
                "SKIPPED: existing_junction_inside_root_still_ok — mklink /J unavailable; case NOT exercised"
            );
            remove_junction(&link);
            let _ = fs::remove_dir_all(&tmp);
            return;
        }

        assert!(
            resolve_contained_path(&root_canon, "link/new.txt", 1).is_ok(),
            "in-root existing junction must remain Ok per existing semantics"
        );

        let patch = "*** Begin Patch\n*** Add File: link/via_junction.txt\n+hello\n*** End Patch";
        apply_patch_to_dir(&root, patch, None).expect("in-root junction apply must succeed");
        assert_eq!(
            fs::read_to_string(real.join("via_junction.txt")).unwrap(),
            "hello\n"
        );

        remove_junction(&link);
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Existing (non-dangling) junction pointing OUTSIDE the root: already
    /// rejected (canonicalized ancestor escapes) — guard against regression.
    #[cfg(windows)]
    #[test]
    fn existing_junction_outside_root_rejected() {
        let tmp = temp_root("junction-outside");
        let root = tmp.join("root");
        let outside = tmp.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let root_canon = fs::canonicalize(&root).unwrap();
        let link = root.join("link");
        if !make_junction(&link, &outside) {
            eprintln!(
                "SKIPPED: existing_junction_outside_root_rejected — mklink /J unavailable; case NOT exercised"
            );
            remove_junction(&link);
            let _ = fs::remove_dir_all(&tmp);
            return;
        }

        let err = resolve_contained_path(&root_canon, "link/pwned.txt", 1).unwrap_err();
        assert!(
            err_reason(&err).contains("Symlink resolves outside workspace root"),
            "expected outside-root symlink rejection, got: {err:?}"
        );

        remove_junction(&link);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn normal_new_nested_file_ok_and_apply_succeeds() {
        let tmp = temp_root("normal-nested");
        let root = tmp.join("root");
        fs::create_dir_all(&root).unwrap();
        let root_canon = fs::canonicalize(&root).unwrap();

        assert!(resolve_contained_path(&root_canon, "a/b/c/new.txt", 1).is_ok());

        let patch = "*** Begin Patch\n*** Add File: a/b/c/new.txt\n+hello\n*** End Patch";
        let summary =
            apply_patch_to_dir(&root, patch, None).expect("normal nested apply must succeed");
        assert_eq!(summary.added, vec!["a/b/c/new.txt".to_string()]);
        assert_eq!(
            fs::read_to_string(root.join("a/b/c/new.txt")).unwrap(),
            "hello\n"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn desktop_harness_trace_serde_roundtrip_and_backwards_compat() {
        // Legacy HarnessGoalState JSON without desktopTrace deserializes cleanly.
        let legacy_json = r#"{"goal":"Build report","items":[],"updatedAtMs":1700000000}"#;
        let legacy: HarnessGoalState = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.goal, "Build report");
        assert!(legacy.items.is_empty());
        assert_eq!(legacy.updated_at_ms, 1_700_000_000);
        assert_eq!(legacy.desktop_trace, None);
        let reserialized = serde_json::to_string(&legacy).unwrap();
        assert!(
            !reserialized.contains("desktopTrace"),
            "None desktop_trace should be omitted: {reserialized}"
        );

        // Default DesktopHarnessTrace & partial JSON deserialization.
        let empty_trace: DesktopHarnessTrace = serde_json::from_str("{}").unwrap();
        assert_eq!(empty_trace, DesktopHarnessTrace::default());
        assert_eq!(empty_trace.target_window, None);
        assert_eq!(empty_trace.last_action, None);
        assert_eq!(empty_trace.completed_steps, 0);
        assert!(!empty_trace.paused_by_user);

        // Step recording, pause state, and full JSON round-trip.
        let mut goal = HarnessGoalState::new("Adjust GPU fan curve");
        goal.record_desktop_step(Some("MSI Afterburner".into()), "desktop_observe");
        goal.record_desktop_step(None, "desktop_act (click [4])");
        goal.mark_desktop_paused(true);

        let trace = goal.desktop_trace.as_ref().expect("trace present");
        assert_eq!(trace.target_window.as_deref(), Some("MSI Afterburner"));
        assert_eq!(trace.last_action.as_deref(), Some("desktop_act (click [4])"));
        assert_eq!(trace.completed_steps, 2);
        assert!(trace.paused_by_user);

        let encoded = serde_json::to_string(&goal).unwrap();
        assert!(encoded.contains("desktopTrace"), "encoded={encoded}");
        assert!(encoded.contains("targetWindow"), "encoded={encoded}");
        assert!(encoded.contains("lastAction"), "encoded={encoded}");
        assert!(encoded.contains("completedSteps"), "encoded={encoded}");
        assert!(encoded.contains("pausedByUser"), "encoded={encoded}");

        let decoded: HarnessGoalState = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, goal);

        goal.clear_desktop_trace();
        assert_eq!(goal.desktop_trace, None);
    }
}
