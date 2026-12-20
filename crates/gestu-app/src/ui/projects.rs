//! Projects screen (S3c): the first fleet UI. Pick a folder, Gestu makes a
//! safe copy per job (worktree, in `run_dispatch`), and every job lands here
//! as a task card. Open a card with a conversation and you are in Chat
//! (`AppController::select_conversation` also switches the route).
//!
//! UX law: icons + numbers over sentences. The only teaching sentences are
//! the empty-projects text below and each preset's own `layman_summary()`;
//! error lines are the backend's layman errors verbatim.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use chrono::{DateTime, Local};
use gestu_storage::models::{
    Project, ReviewAnnotation, SafetyPreset, ScheduledTask, WorkTask, WorkTaskStatus,
};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, Entity, FocusHandle, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, GestuSemantics, GestuSpacing, GestuTypeScale};

/// Empty-state teaching sentence (the only one on this screen besides the
/// preset summaries). Locked by test — do not paraphrase.
pub const EMPTY_PROJECTS_TEXT: &str = "Projects are folders Gestu works in. Pick a folder to start \u{2014} Gestu makes a safe copy for each job, so your original only changes when you choose Keep.";

/// Empty-tasks line, shown above the new-job form.
pub const EMPTY_TASKS_TEXT: &str = "No jobs yet \u{2014} use New job to describe one.";

/// Clear-finished button label (tasks header, shown when finished jobs exist).
pub const CLEAR_FINISHED_LABEL: &str = "Clear finished";

/// Clear-finished button label while the confirmation gate is outstanding.
pub const CLEARING_FINISHED_LABEL: &str = "Clearing\u{2026}";

/// S6a: shown when every task is finished and the filter hides them.
pub const NO_CURRENT_JOBS_TEXT: &str = "No current jobs.";

/// S7b: Scheduled section header (right column, below the task list).
pub const SCHEDULED_SECTION_HEADER: &str = "Scheduled";

/// S7b: shown when the selected project has no scheduled tasks.
pub const SCHEDULED_EMPTY_TEXT: &str = "Nothing scheduled yet.";

/// S7b: add-form kind label.
pub const SCHEDULE_RUNS_LABEL: &str = "Runs";

/// S7b: add-form kind chip labels.
pub const SCHEDULE_KIND_EVERY_DAY_LABEL: &str = "Every day";
pub const SCHEDULE_KIND_WEEKDAYS_LABEL: &str = "Weekdays";
pub const SCHEDULE_KIND_WEEKLY_LABEL: &str = "Weekly";

/// S7b: weekday chips in display order: `(cron day-of-week, label)`
/// with cron numbering `0 = Sunday .. 6 = Saturday` (see
/// `gestu_storage::cron`).
pub const SCHEDULE_WEEKDAYS: [(u8, &str); 7] = [
    (1, "Mon"),
    (2, "Tue"),
    (3, "Wed"),
    (4, "Thu"),
    (5, "Fri"),
    (6, "Sat"),
    (0, "Sun"),
];

/// S7b: time field placeholder.
pub const SCHEDULE_TIME_PLACEHOLDER: &str = "09:00";

/// S7b: new-scheduled-task prompt placeholder.
pub const SCHEDULED_PROMPT_PLACEHOLDER: &str = "What should happen?";

/// S7b: add-form submit label.
pub const SCHEDULE_SUBMIT_LABEL: &str = "Schedule";

/// S31: per-row edit button label.
pub const EDIT_LABEL: &str = "Edit";

/// S31: form submit label while editing an existing scheduled task.
pub const SAVE_CHANGES_LABEL: &str = "Save changes";

/// S31: button beside Save that exits edit mode.
pub const CANCEL_EDIT_LABEL: &str = "Cancel edit";

/// S7b: validation error, time not strictly `HH:MM` (24-hour).
pub const SCHEDULE_TIME_ERROR: &str = "Use 24-hour time like 09:30.";

/// S7b: validation error, prompt blank.
pub const SCHEDULE_PROMPT_ERROR: &str = "Tell Gestu what should happen.";

/// Prompt textarea placeholder.
pub const PROMPT_PLACEHOLDER: &str = "What would you like done?";

/// Browser toolbar toggle label (S4).
pub const BROWSER_TOGGLE_LABEL: &str = "Browser";

/// Address bar placeholder.
pub const BROWSER_ADDRESS_PLACEHOLDER: &str = "Type a web address";

/// Design Mode toggle labels (off / armed), one line each.
pub const DESIGN_MODE_OFF_LABEL: &str = "Select element";
pub const DESIGN_MODE_ON_LABEL: &str = "Selecting\u{2026}";

/// S4b: pop-out toggle labels (docked / popped), one line each.
pub const BROWSER_POP_OUT_LABEL: &str = "Pop out";
pub const BROWSER_DOCK_LABEL: &str = "Dock";

/// S4b: pop-out toggle label for the current state.
pub fn browser_pop_toggle_label(popped: bool) -> &'static str {
    if popped {
        BROWSER_DOCK_LABEL
    } else {
        BROWSER_POP_OUT_LABEL
    }
}

/// S4b: pop-out toggle icon. `Maximize2`/`Minimize2` are in the
/// curated set; `ExternalLink` was rejected for this button because
/// the neighboring open-external button already uses it.
pub fn browser_pop_toggle_icon(popped: bool) -> IconName {
    if popped {
        IconName::Minimize2
    } else {
        IconName::Maximize2
    }
}

/// First-open browser hint (one-time per profile). Dismissal persists
/// via `AppSettings::dismiss_tip` under this id — deliberately NOT a
/// `tips.rs` entry: that file's priority list is this screen's tip bar,
/// and the browser hint belongs to the browser view itself.
pub const BROWSER_HINT_ID: &str = "tip.browser_first";
pub const BROWSER_HINT_TEXT: &str = "This is a mini web browser inside Gestu. Pages stay here. Press Esc in the page to come back to Gestu.";

/// S5 review-view strings (UX law: every visible string is listed here).
pub const REVIEW_BACK_LABEL: &str = "\u{2190} Back to jobs";

/// Review header button: continue this job's conversation in the Harness terminal view.
pub const OPEN_IN_HARNESS_LABEL: &str = "Open in Harness";
pub const REVIEW_KEEP_LABEL: &str = "Keep changes";
pub const REVIEW_PUSH_LABEL: &str = "Push";
pub const REVIEW_PR_LABEL: &str = "Create PR";
pub const REVIEW_PUSHED_LABEL: &str = "Pushed";
pub const REVIEW_ASK_LABEL: &str = "Ask for changes";
pub const REVIEW_UNDO_LABEL: &str = "Undo\u{2026}";
pub const REVIEW_NEW_LABEL: &str = "New";
pub const REVIEW_BINARY_LABEL: &str = "Binary file";
pub const REVIEW_ADD_NOTE_LABEL: &str = "Add note";
pub const STOP_JOB_LABEL: &str = "Stop job";

/// Per-card Discard label for awaiting-review jobs (same Undo flow as review).
pub const DISCARD_JOB_LABEL: &str = "Discard";
pub const REVIEW_NOTE_PLACEHOLDER: &str = "What should change here?";

/// Byte cap for the synthesized untracked-file view (mirrors the
/// `diff_text` 512 KiB cap in `gestu_tools::git`).
pub const MAX_UNTRACKED_BYTES: usize = 512 * 1024;

// ---------------------------------------------------------------------------
// S5: unified-diff parser (pure, UI-side rendering shapes)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewLine {
    pub kind: ReviewLineKind,
    /// Line content without the leading diff marker (`+`/`-`/` `).
    pub content: String,
    pub old_lineno: Option<u32>,
    pub new_lineno: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewHunk {
    /// Full `@@ ... @@` header line (muted in the UI).
    pub header: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<ReviewLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFile {
    pub path: String,
    pub old_path: Option<String>,
    pub is_new: bool,
    pub is_binary: bool,
    pub additions: usize,
    pub deletions: usize,
    pub hunks: Vec<ReviewHunk>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDiff {
    pub files: Vec<ReviewFile>,
}

/// Annotation anchor the inline composer is attached to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationTarget {
    pub path: String,
    pub line: i64,
    /// `"right"` for added lines, `"left"` for removed lines.
    pub side: String,
}

fn parse_range(token: &str) -> (u32, u32) {
    // `-a[,b]` / `+c[,d]`; b/d default to 1 when omitted.
    let body = token.strip_prefix(['-', '+']).unwrap_or(token);
    match body.split_once(',') {
        Some((start, count)) => (start.parse().unwrap_or(0), count.parse().unwrap_or(1)),
        None => (body.parse().unwrap_or(0), 1),
    }
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let mut tokens = line.split_whitespace();
    let _open = tokens.next()?;
    if _open != "@@" {
        return None;
    }
    let (old_start, old_lines) = parse_range(tokens.next()?);
    let (new_start, new_lines) = parse_range(tokens.next()?);
    Some((old_start, old_lines, new_start, new_lines))
}

/// Strip the `a/`/`b/` prefix git puts on diff paths; `/dev/null` -> None.
fn diff_path(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "/dev/null" {
        return None;
    }
    let stripped = raw
        .strip_prefix("a/")
        .or_else(|| raw.strip_prefix("b/"))
        .unwrap_or(raw);
    // Git quotes unusual paths ("\"src/a b.rs\""); keep the inner text.
    let stripped = stripped.trim_matches('"');
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

/// Parse `git diff` unified output into files/hunks/lines. Robust to
/// file headers, hunk headers, binary markers, and the S2a truncation
/// marker (unrecognized lines end the current hunk's line intake only
/// when they start a new section; `\ No newline` lines are skipped).
#[allow(unused_assignments)]
pub fn parse_unified_diff(text: &str) -> ReviewDiff {
    let mut files: Vec<ReviewFile> = Vec::new();
    let mut current: Option<ReviewFile> = None;
    let mut old_lineno: u32 = 0;
    let mut new_lineno: u32 = 0;
    let mut in_hunk = false;

    macro_rules! flush {
        () => {
            if let Some(mut f) = current.take() {
                let (mut adds, mut dels) = (0usize, 0usize);
                for hunk in &f.hunks {
                    for line in &hunk.lines {
                        match line.kind {
                            ReviewLineKind::Added => adds += 1,
                            ReviewLineKind::Removed => dels += 1,
                            ReviewLineKind::Context => {}
                        }
                    }
                }
                f.additions = adds;
                f.deletions = dels;
                files.push(f);
            }
            in_hunk = false;
        };
    }

    for raw_line in text.lines() {
        if let Some(rest) = raw_line.strip_prefix("diff --git ") {
            flush!();
            // `a/<path> b/<path>` — the ---/+++ lines below are
            // authoritative; this is only the initial guess.
            let guess = rest
                .rsplit(" b/")
                .next()
                .and_then(diff_path)
                .unwrap_or_else(|| rest.trim().to_string());
            current = Some(ReviewFile {
                path: guess,
                old_path: None,
                is_new: false,
                is_binary: false,
                additions: 0,
                deletions: 0,
                hunks: Vec::new(),
            });
            continue;
        }
        let Some(file) = current.as_mut() else {
            continue;
        };
        if raw_line.starts_with("new file mode") {
            file.is_new = true;
            continue;
        }
        if raw_line.starts_with("Binary files ") && raw_line.contains(" differ") {
            file.is_binary = true;
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix("--- ") {
            file.old_path = diff_path(rest);
            if file.old_path.is_none() {
                file.is_new = true;
            }
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix("+++ ") {
            match diff_path(rest) {
                Some(p) => file.path = p,
                // Deleted file: +++ is /dev/null, keep the old path.
                None => {
                    if let Some(old) = &file.old_path {
                        file.path = old.clone();
                    }
                }
            }
            continue;
        }
        if raw_line.starts_with("@@") {
            let Some((os, ol, ns, nl)) = parse_hunk_header(raw_line) else {
                continue;
            };
            old_lineno = os;
            new_lineno = ns;
            in_hunk = true;
            file.hunks.push(ReviewHunk {
                header: raw_line.to_string(),
                old_start: os,
                old_lines: ol,
                new_start: ns,
                new_lines: nl,
                lines: Vec::new(),
            });
            continue;
        }
        if !in_hunk {
            continue;
        }
        // Inside a hunk: `+`/`-`/` ` markers, `\ No newline` is skipped.
        let (kind, content) = if let Some(c) = raw_line.strip_prefix('+') {
            (ReviewLineKind::Added, c)
        } else if let Some(c) = raw_line.strip_prefix('-') {
            (ReviewLineKind::Removed, c)
        } else if let Some(c) = raw_line.strip_prefix(' ') {
            (ReviewLineKind::Context, c)
        } else if raw_line.is_empty() {
            (ReviewLineKind::Context, "")
        } else {
            continue;
        };
        let line = ReviewLine {
            kind,
            content: content.to_string(),
            old_lineno: match kind {
                ReviewLineKind::Context | ReviewLineKind::Removed => Some(old_lineno),
                ReviewLineKind::Added => None,
            },
            new_lineno: match kind {
                ReviewLineKind::Context | ReviewLineKind::Added => Some(new_lineno),
                ReviewLineKind::Removed => None,
            },
        };
        match kind {
            ReviewLineKind::Context => {
                old_lineno += 1;
                new_lineno += 1;
            }
            ReviewLineKind::Added => new_lineno += 1,
            ReviewLineKind::Removed => old_lineno += 1,
        }
        if let Some(hunk) = file.hunks.last_mut() {
            hunk.lines.push(line);
        }
    }
    flush!();
    ReviewDiff { files }
}

fn bytes_look_binary(bytes: &[u8]) -> bool {
    let sniff = &bytes[..bytes.len().min(8192)];
    sniff.contains(&0)
}

/// Synthesize the all-added view for an untracked file (S5): `git diff`
/// never shows untracked content, so the reviewer reads it from disk.
/// Bounded to [`MAX_UNTRACKED_BYTES`]; NUL-sniffed binary files get an
/// empty, binary-marked file instead of a line view.
pub fn build_untracked_file(path: &str, bytes: &[u8]) -> ReviewFile {
    if bytes_look_binary(bytes) {
        return ReviewFile {
            path: path.to_string(),
            old_path: None,
            is_new: true,
            is_binary: true,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
        };
    }
    let cap = bytes.len().min(MAX_UNTRACKED_BYTES);
    let text = String::from_utf8_lossy(&bytes[..cap]).into_owned();
    let lines: Vec<ReviewLine> = text
        .lines()
        .enumerate()
        .map(|(i, content)| ReviewLine {
            kind: ReviewLineKind::Added,
            content: content.to_string(),
            old_lineno: None,
            new_lineno: Some(u32::try_from(i + 1).unwrap_or(u32::MAX)),
        })
        .collect();
    let count = lines.len();
    let path = path.to_string();
    ReviewFile {
        additions: count,
        hunks: vec![ReviewHunk {
            header: String::new(),
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: u32::try_from(count).unwrap_or(u32::MAX),
            lines,
        }],
        path,
        old_path: None,
        is_new: true,
        is_binary: false,
        deletions: 0,
    }
}

/// Browser right-pane width bounds (logical px), mirroring the
/// harness split-preview clamp so the two splitters feel alike.
pub const BROWSER_PANE_DEFAULT_WIDTH: f32 = 460.0;
pub const BROWSER_PANE_MIN_WIDTH: f32 = 260.0;
pub const BROWSER_PANE_MAX_WIDTH: f32 = 760.0;

/// Clamp a browser pane width into [260, 760]; non-finite input falls
/// back to the default rather than poisoning layout.
pub fn clamp_browser_pane_width(w: f32) -> f32 {
    if !w.is_finite() {
        BROWSER_PANE_DEFAULT_WIDTH
    } else {
        w.clamp(BROWSER_PANE_MIN_WIDTH, BROWSER_PANE_MAX_WIDTH)
    }
}

/// Pane width for a divider drag. The browser is the RIGHT pane, so
/// dragging the divider right shrinks it: width = start - dx (the
/// harness split-preview convention).
pub fn browser_width_for_drag(start_width: f32, start_x: f32, mouse_x: f32) -> f32 {
    clamp_browser_pane_width(start_width - (mouse_x - start_x))
}

#[cfg(test)]
mod browser_pane_width_tests {
    use super::*;

    #[test]
    fn browser_pane_width_clamps_and_drags() {
        assert_eq!(clamp_browser_pane_width(100.0), BROWSER_PANE_MIN_WIDTH);
        assert_eq!(clamp_browser_pane_width(9000.0), BROWSER_PANE_MAX_WIDTH);
        assert_eq!(
            clamp_browser_pane_width(f32::NAN),
            BROWSER_PANE_DEFAULT_WIDTH
        );
        assert_eq!(
            clamp_browser_pane_width(f32::INFINITY),
            BROWSER_PANE_DEFAULT_WIDTH
        );
        // Drag right shrinks the right pane; drag left grows it.
        assert_eq!(browser_width_for_drag(460.0, 500.0, 560.0), 400.0);
        assert_eq!(browser_width_for_drag(460.0, 500.0, 440.0), 520.0);
        assert_eq!(
            browser_width_for_drag(460.0, 500.0, 900.0),
            BROWSER_PANE_MIN_WIDTH
        );
    }
}

/// UI-owned state for the Projects screen. Lives in `GestuShell` behind
/// `Arc<Mutex<..>>` (the sidebar rename-slot precedent); the prompt entity
/// follows the composer/harness-prompt ownership pattern.
pub struct ProjectsUiState {
    pub selected_project_id: Option<String>,
    pub prompt: Entity<TextareaState>,
    pub preset: SafetyPreset,
    /// Create-project error (backend layman text verbatim).
    pub error: Option<String>,
    /// New-job form error (backend layman text verbatim).
    pub form_error: Option<String>,
    /// S4: Browser view replaces the task-list area when open.
    pub browser_open: bool,
    /// S4b: browser pane popped out into its own window. Reset to
    /// false whenever the Browser view closes (toggle/pick) and on
    /// project switch (both paths dock the host pane first).
    pub browser_popped: bool,
    /// Browser right-pane width (logical px) and the active divider
    /// drag `(start_mouse_x, start_width)` while one is in flight.
    pub browser_pane_width: f32,
    pub browser_drag_start: Option<(f32, f32)>,
    /// S4: address bar (Enter navigates; shell subscribes PressEnter).
    pub browser_address: Entity<InputState>,
    /// Inline new-profile name input shown when the user clicks `+ Profile` in the browser bar.
    pub browser_profile_name: Entity<InputState>,
    /// S5: review view replaces the task-list area for this task.
    pub review_task_id: Option<String>,
    /// S5: review backend error (layman text verbatim).
    pub review_error: Option<String>,
    /// S5: line the inline annotation composer hangs under.
    pub annotation_target: Option<AnnotationTarget>,
    /// S5: annotation composer input (created lazily by the shell's
    /// review callback on first line click; `window` is needed there).
    pub annotation_input: Option<Entity<InputState>>,
    /// Segmented jobs-list filter (default: Needs review).
    pub filter: ProjectsFilter,
    /// New-job form expanded (progressive disclosure; collapsed by default).
    pub show_new_job_form: bool,
    pub clear_finished_pending: bool,
    pub review_focus: Option<FocusHandle>,
    /// S7b: scheduled-task prompt (mirrors the new-job `prompt`
    /// construction: a `TextareaState` owned by the shell).
    pub scheduled_prompt: Entity<TextareaState>,
    /// S7b: scheduled-task time of day (`HH:MM`, single-line).
    pub scheduled_time: Entity<InputState>,
    /// S7b: scheduled-task kind radio (default Every day).
    pub scheduled_kind: ScheduleKind,
    /// S7b: scheduled-task weekday (cron dow `0 = Sun .. 6 = Sat`;
    /// only used when `scheduled_kind` is Weekly; default Mon).
    pub scheduled_weekday: u8,
    /// S7b: scheduled-task safety preset (default Standard; separate
    /// from the new-job `preset` so the two forms never alias).
    pub scheduled_preset: SafetyPreset,
    /// S7b: scheduled-form validation error (layman text verbatim).
    pub scheduled_error: Option<String>,
    /// S31: scheduled task currently loaded in the form for editing;
    /// `None` = the form creates a new task.
    pub editing_scheduled_id: Option<String>,
}

impl ProjectsUiState {
    pub fn new(
        prompt: Entity<TextareaState>,
        browser_address: Entity<InputState>,
        browser_profile_name: Entity<InputState>,
        scheduled_prompt: Entity<TextareaState>,
        scheduled_time: Entity<InputState>,
    ) -> Self {
        Self {
            selected_project_id: None,
            prompt,
            preset: SafetyPreset::default(),
            error: None,
            form_error: None,
            browser_open: false,
            browser_popped: false,
            browser_pane_width: BROWSER_PANE_DEFAULT_WIDTH,
            browser_drag_start: None,
            browser_address,
            browser_profile_name,
            review_task_id: None,
            review_error: None,
            annotation_target: None,
            annotation_input: None,
            filter: ProjectsFilter::default(),
            show_new_job_form: false,
            clear_finished_pending: false,
            review_focus: None,
            scheduled_prompt,
            scheduled_time,
            scheduled_kind: ScheduleKind::EveryDay,
            scheduled_weekday: 1,
            scheduled_preset: SafetyPreset::Safe,
            scheduled_error: None,
            editing_scheduled_id: None,
        }
    }
}

/// S5: every review interaction, funneled through one shell callback
/// (the shell owns the `ProjectsUiState` slot; see `shell.rs`).
#[derive(Debug, Clone)]
pub enum ReviewUiAction {
    Open(String),
    Close,
    OpenInHarness {
        conversation_id: String,
    },
    Line {
        path: String,
        line: i64,
        side: String,
    },
    AddNote {
        task_id: String,
    },
    Resolve(String),
    Keep {
        task_id: String,
    },
    Ask {
        task_id: String,
    },
    Undo {
        task_id: String,
    },
    Push {
        task_id: String,
    },
    CreatePr {
        task_id: String,
    },
    CancelDispatch {
        task_id: String,
    },
}

/// State-mutating actions live in the shell (it owns `ProjectsUiState`);
/// read-only controller calls (task -> conversation) stay in this module,
/// mirroring the sidebar rows.
pub struct ProjectsCallbacks {
    pub on_select_project: Arc<dyn Fn(String, &mut App) + 'static>,
    pub on_new_project: Arc<dyn Fn(&mut App) + 'static>,
    pub on_preset_change: Arc<dyn Fn(SafetyPreset, &mut App) + 'static>,
    pub on_start_job: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
    /// Opens the help overlay (tip bar "Learn more"; window needed to
    /// focus the help search input).
    pub on_open_help: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
    /// S4: toggle the Browser view (window needed to seed the address
    /// bar with the project's stored URL on open).
    pub on_toggle_browser: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
    /// S4b: toggle pop-out/dock for the browser pane (shell flips
    /// `browser_popped` and calls `browser_pane::pop_out()/dock()`).
    pub on_pop_out_toggle: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
    /// Browser right-pane divider drag (shell owns the state slot;
    /// mouse x in window logical px). Move/end report whether they
    /// changed anything so the shell can refresh.
    pub on_browser_drag_start: Arc<dyn Fn(f32, &mut App) + 'static>,
    pub on_browser_drag_move: Arc<dyn Fn(f32, &mut App) + 'static>,
    pub on_browser_drag_end: Arc<dyn Fn(&mut App) + 'static>,
    /// S5: review open/close/annotate/keep/ask/undo (shell owns the
    /// state slot + async gate spawns; see `ReviewUiAction`).
    pub on_review_action: Arc<dyn Fn(ReviewUiAction, &mut Window, &mut App) + 'static>,
    /// Segmented jobs-list filter setter (shell owns the slot).
    pub on_set_filter: Arc<dyn Fn(ProjectsFilter, &mut App) + 'static>,
    /// Toggle the collapsed new-job form (shell owns the slot).
    pub on_toggle_new_job: Arc<dyn Fn(&mut App) + 'static>,
    pub on_clear_finished: Arc<dyn Fn(String, &mut App) + 'static>,
    /// S7b: validate the scheduled form and create the task for the
    /// selected project (shell reads the entities, like
    /// `on_start_job`; window needed to clear the prompt).
    pub on_create_scheduled: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
    /// S7b: delete a scheduled task by id. Immediate by design (v1):
    /// the only loss is the schedule itself, and there is no undo.
    pub on_delete_scheduled: Arc<dyn Fn(String, &mut App) + 'static>,
    /// S7b: scheduled kind radio (mirrors `on_preset_change`).
    pub on_scheduled_kind_change: Arc<dyn Fn(ScheduleKind, &mut App) + 'static>,
    /// S7b: scheduled weekday chip (cron dow).
    pub on_scheduled_weekday_change: Arc<dyn Fn(u8, &mut App) + 'static>,
    /// S7b: scheduled preset chips (separate from the new-job preset).
    pub on_scheduled_preset_change: Arc<dyn Fn(SafetyPreset, &mut App) + 'static>,
    /// S31: load a scheduled task into the form for editing (shell
    /// prefills the prompt/time entities and records the id in
    /// `ProjectsUiState::editing_scheduled_id`).
    pub on_edit_scheduled: Arc<dyn Fn(String, &mut Window, &mut App) + 'static>,
    /// S31: exit edit mode, clearing the editing id and the form.
    pub on_cancel_scheduled_edit: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
}

/// Short chip label for a preset (chip row, left to right in
/// `SafetyPreset::ALL` order).
pub fn preset_label(preset: SafetyPreset) -> &'static str {
    match preset {
        SafetyPreset::Safe => "Safe",
        SafetyPreset::Standard => "Standard",
        SafetyPreset::FullAccess => "Full access",
    }
}

/// S7b: preset chip label for a stored preset id (`safe` /
/// `standard` / `full_access`, see `SafetyPreset::id`). Unknown ids
/// yield `None` so a row shows no chip rather than reinterpreting a
/// corrupt stored value (dispatch resolution stays `from_name`'s job).
pub fn preset_label_for_id(id: &str) -> Option<&'static str> {
    match id.trim() {
        "safe" => Some(preset_label(SafetyPreset::Safe)),
        "standard" => Some(preset_label(SafetyPreset::Standard)),
        "full_access" => Some(preset_label(SafetyPreset::FullAccess)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// S7b: scheduled tasks — pure helpers (cron label / builder / predicates)
// ---------------------------------------------------------------------------

/// S7b: schedule kind chosen in the add form (radio chips).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleKind {
    EveryDay,
    Weekdays,
    Weekly,
}

impl ScheduleKind {
    pub const ALL: &'static [ScheduleKind] = &[Self::EveryDay, Self::Weekdays, Self::Weekly];
}

/// S7b: chip label for a schedule kind.
pub fn schedule_kind_label(kind: ScheduleKind) -> &'static str {
    match kind {
        ScheduleKind::EveryDay => SCHEDULE_KIND_EVERY_DAY_LABEL,
        ScheduleKind::Weekdays => SCHEDULE_KIND_WEEKDAYS_LABEL,
        ScheduleKind::Weekly => SCHEDULE_KIND_WEEKLY_LABEL,
    }
}

/// S7b: weekday label for a cron day-of-week (`0`/`7` = Sunday,
/// `1` = Monday, .. `6` = Saturday); `None` outside `0..=7`.
pub fn weekday_label(cron_dow: u8) -> Option<&'static str> {
    SCHEDULE_WEEKDAYS
        .iter()
        .find(|(dow, _)| *dow == cron_dow || (cron_dow == 7 && *dow == 0))
        .map(|(_, label)| *label)
}

/// S7b: validate a form time strictly as `\d\d:\d\d` with hour
/// `00..=23` and minute `00..=59`; returns `(hour, minute)` or the
/// layman time error.
fn parse_schedule_time(time: &str) -> Result<(u32, u32), String> {
    let bytes = time.as_bytes();
    let well_formed = bytes.len() == 5
        && bytes[2] == b':'
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit();
    if !well_formed {
        return Err(SCHEDULE_TIME_ERROR.to_string());
    }
    let hour: u32 = time[..2]
        .parse()
        .map_err(|_| SCHEDULE_TIME_ERROR.to_string())?;
    let minute: u32 = time[3..]
        .parse()
        .map_err(|_| SCHEDULE_TIME_ERROR.to_string())?;
    if hour > 23 || minute > 59 {
        return Err(SCHEDULE_TIME_ERROR.to_string());
    }
    Ok((hour, minute))
}

/// S7b: inverse of [`schedule_label`]'s preset forms — build the stored
/// 5-field cron (`minute hour dom month dow`) for a form selection:
///
/// - every day: `m h * * *`
/// - weekdays: `m h * * 1-5`
/// - weekly: `m h * * <dow>` — `weekday` is a cron day-of-week
///   (`0 = Sunday .. 6 = Saturday`) and is required iff `kind` is
///   [`ScheduleKind::Weekly`], and ignored (rejected) otherwise.
///
/// `time` must be strictly `HH:MM` 24-hour; anything else (and any
/// weekday/kind mismatch, which the form cannot produce — the weekday
/// row defaults to Monday) yields [`SCHEDULE_TIME_ERROR`] so no extra
/// copy enters the UI.
pub fn schedule_chip_to_cron(
    kind: ScheduleKind,
    weekday: Option<u8>,
    time: &str,
) -> Result<String, String> {
    let (hour, minute) = parse_schedule_time(time.trim())?;
    let dow_field = match kind {
        ScheduleKind::EveryDay => {
            if weekday.is_some() {
                return Err(SCHEDULE_TIME_ERROR.to_string());
            }
            "*".to_string()
        }
        ScheduleKind::Weekdays => {
            if weekday.is_some() {
                return Err(SCHEDULE_TIME_ERROR.to_string());
            }
            "1-5".to_string()
        }
        ScheduleKind::Weekly => {
            let dow = weekday
                .filter(|d| *d <= 6)
                .ok_or_else(|| SCHEDULE_TIME_ERROR.to_string())?;
            dow.to_string()
        }
    };
    Ok(format!("{minute} {hour} * * {dow_field}"))
}

/// S7b: validate the add form and build what the create callback
/// stores: `(trimmed prompt, cron)`. Prompt-blank is reported before
/// the time error so an untouched form asks for the prompt first.
pub fn scheduled_form_cron(
    prompt: &str,
    time: &str,
    kind: ScheduleKind,
    weekday: Option<u8>,
) -> Result<(String, String), String> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(SCHEDULE_PROMPT_ERROR.to_string());
    }
    let cron = schedule_chip_to_cron(kind, weekday, time)?;
    Ok((prompt.to_string(), cron))
}

/// S7b: plain row label for a stored scheduled task, derived from its
/// stored cron expression:
///
/// - `m h * * *` → `Every day HH:MM`
/// - `m h * * 1-5` → `Weekdays HH:MM`
/// - `m h * * <dow>` → `Weekly <Mon|..|Sun> HH:MM`
///
/// `HH:MM` is zero-padded. Any stored form that is not one of these
/// presets (including no cron at all) falls back to `Cron <expr>`.
pub fn schedule_label(task: &ScheduledTask) -> String {
    let expr = task.cron.as_deref().unwrap_or("").trim();
    let fallback = if expr.is_empty() {
        "Cron".to_string()
    } else {
        format!("Cron {expr}")
    };
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 || fields[2] != "*" || fields[3] != "*" {
        return fallback;
    }
    let (Ok(minute), Ok(hour)) = (fields[0].parse::<u32>(), fields[1].parse::<u32>()) else {
        return fallback;
    };
    if minute > 59 || hour > 23 {
        return fallback;
    }
    let time = format!("{hour:02}:{minute:02}");
    match fields[4] {
        "*" => format!("{SCHEDULE_KIND_EVERY_DAY_LABEL} {time}"),
        "1-5" => format!("{SCHEDULE_KIND_WEEKDAYS_LABEL} {time}"),
        dow => match dow.parse::<u8>().ok().and_then(weekday_label) {
            Some(day) if dow.bytes().all(|b| b.is_ascii_digit()) => {
                format!("{SCHEDULE_KIND_WEEKLY_LABEL} {day} {time}")
            }
            _ => fallback,
        },
    }
}

/// S7b: is this stored task bound to `project_id`?
pub fn is_scheduled_for_project(task: &ScheduledTask, project_id: &str) -> bool {
    task.project_id.as_deref() == Some(project_id)
}

/// S31: scheduled-form values derived from a stored task when the user
/// clicks Edit — the inverse of [`scheduled_form_cron`] /
/// [`schedule_chip_to_cron`], so saving an untouched prefill rebuilds
/// the same cron for every preset form the form supports. Stored
/// crons outside those presets (`schedule_label`'s fallback forms)
/// prefill as Every day at the stored next-fire time of day (local),
/// or the `09:00` placeholder value when there is no usable stamp —
/// the kind/time edits are then the user's, exactly like a fresh form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledEditPrefill {
    pub prompt: String,
    pub kind: ScheduleKind,
    pub weekday: u8,
    pub time: String,
    pub preset: SafetyPreset,
}

pub fn scheduled_edit_prefill(task: &ScheduledTask) -> ScheduledEditPrefill {
    let preset = task
        .safety_preset
        .as_deref()
        .map(SafetyPreset::from_name)
        .unwrap_or(SafetyPreset::Safe);
    let fallback_time = if task.scheduled_at_epoch_ms > 0 {
        DateTime::from_timestamp_millis(task.scheduled_at_epoch_ms)
            .map(|dt| {
                let local: DateTime<Local> = dt.into();
                local.format("%H:%M").to_string()
            })
            .unwrap_or_else(|| SCHEDULE_TIME_PLACEHOLDER.to_string())
    } else {
        SCHEDULE_TIME_PLACEHOLDER.to_string()
    };
    let (kind, weekday, time) = scheduled_prefill_schedule(task.cron.as_deref()).unwrap_or((
        ScheduleKind::EveryDay,
        1,
        fallback_time,
    ));
    ScheduledEditPrefill {
        prompt: task.prompt.clone(),
        kind,
        weekday,
        time,
        preset,
    }
}

/// S31: `(kind, weekday, HH:MM)` for the preset cron forms
/// [`schedule_chip_to_cron`] builds; `None` for any other stored form
/// (mirrors the accepted forms in [`schedule_label`], including
/// Sunday written as `7`).
fn scheduled_prefill_schedule(cron: Option<&str>) -> Option<(ScheduleKind, u8, String)> {
    let expr = cron?.trim();
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 || fields[2] != "*" || fields[3] != "*" {
        return None;
    }
    let minute: u32 = fields[0].parse().ok()?;
    let hour: u32 = fields[1].parse().ok()?;
    if minute > 59
        || hour > 23
        || !fields[0].bytes().all(|b| b.is_ascii_digit())
        || !fields[1].bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let time = format!("{hour:02}:{minute:02}");
    match fields[4] {
        "*" => Some((ScheduleKind::EveryDay, 1, time)),
        "1-5" => Some((ScheduleKind::Weekdays, 1, time)),
        dow if dow.bytes().all(|b| b.is_ascii_digit()) => {
            let dow: u8 = dow.parse().ok()?;
            match dow {
                0..=6 => Some((ScheduleKind::Weekly, dow, time)),
                7 => Some((ScheduleKind::Weekly, 0, time)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Needs-you strip text, e.g. `● 3 need your answer`.
pub fn needs_you_chip_text(count: usize) -> String {
    format!("\u{25cf} {} need your answer", count)
}

/// The project the screen shows: the stored selection when it still
/// exists, else the first project. Pure so the shell's start-job callback
/// resolves the same id the render used.
pub fn effective_selected_id(projects: &[Project], selected: Option<&str>) -> Option<String> {
    if let Some(id) = selected
        && projects.iter().any(|p| p.id == id)
    {
        return Some(id.to_string());
    }
    projects.first().map(|p| p.id.clone())
}

/// Task title derived from the prompt the user typed: first non-empty
/// line, whitespace collapsed, capped at 80 chars (+ "…" when cut).
/// Only ever called after validation, so the fallback is unreachable in
/// practice; it exists so the helper stays total.
pub fn title_from_prompt(prompt: &str) -> String {
    let first = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    crate::ui::approvals::truncate_summary(first, 80)
}

/// Coarse tone of a task status, for chip coloring with existing tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Muted,
    Info,
    Warn,
    Ok,
    Error,
}

pub fn status_tone(status: WorkTaskStatus) -> StatusTone {
    match status {
        WorkTaskStatus::Queued | WorkTaskStatus::Cancelled => StatusTone::Muted,
        WorkTaskStatus::Running => StatusTone::Info,
        WorkTaskStatus::AwaitingReview | WorkTaskStatus::ChangesRequested => StatusTone::Warn,
        WorkTaskStatus::Done => StatusTone::Ok,
        WorkTaskStatus::Failed => StatusTone::Error,
    }
}

/// S6a: plain-char status glyph (Orca semantics) + its tone, prefixed
/// to the status label in the task chip. No new words — glyphs only.
pub(crate) fn status_glyph(status: WorkTaskStatus) -> (&'static str, StatusTone) {
    match status {
        WorkTaskStatus::Queued => ("\u{25cf}", StatusTone::Muted),
        WorkTaskStatus::Running => ("\u{25cf}", StatusTone::Info),
        WorkTaskStatus::AwaitingReview => ("?", StatusTone::Warn),
        WorkTaskStatus::ChangesRequested => ("?", StatusTone::Warn),
        WorkTaskStatus::Done => ("\u{2713}", StatusTone::Ok),
        WorkTaskStatus::Failed => ("!", StatusTone::Error),
        WorkTaskStatus::Cancelled => ("\u{00d7}", StatusTone::Muted),
    }
}

/// S6a: a finished task (hidden by the list filter unless toggled on).
pub fn is_finished(status: WorkTaskStatus) -> bool {
    matches!(status, WorkTaskStatus::Done | WorkTaskStatus::Cancelled)
}

/// Jobs-list segment filter (macOS-style segmented control; default
/// surfaces what needs the user, everything else is one click away).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectsFilter {
    #[default]
    NeedsReview,
    Working,
    Failed,
    Finished,
    All,
}

impl ProjectsFilter {
    pub const ALL: [Self; 5] = [
        Self::NeedsReview,
        Self::Working,
        Self::Failed,
        Self::Finished,
        Self::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsReview => "Needs review",
            Self::Working => "Working",
            Self::Failed => "Failed",
            Self::Finished => "Finished",
            Self::All => "All",
        }
    }

    pub fn includes(self, status: WorkTaskStatus) -> bool {
        match self {
            Self::NeedsReview => matches!(
                status,
                WorkTaskStatus::AwaitingReview | WorkTaskStatus::ChangesRequested
            ),
            Self::Working => matches!(status, WorkTaskStatus::Running | WorkTaskStatus::Queued),
            Self::Failed => status == WorkTaskStatus::Failed,
            Self::Finished => is_finished(status),
            Self::All => true,
        }
    }
}

/// Segment-filter predicate for the task list.
pub fn task_visible(status: WorkTaskStatus, filter: ProjectsFilter) -> bool {
    filter.includes(status)
}

/// Partitions visible tasks into display groups (Needs review → Working →
/// Failed → Finished), preserving the incoming sorted order within each
/// group; empty groups are omitted.
pub fn project_task_groups<'a>(tasks: &[&'a WorkTask]) -> Vec<(&'static str, Vec<&'a WorkTask>)> {
    [
        ("Needs review", ProjectsFilter::NeedsReview),
        ("Working", ProjectsFilter::Working),
        ("Failed", ProjectsFilter::Failed),
        ("Finished", ProjectsFilter::Finished),
    ]
    .into_iter()
    .filter_map(|(label, f)| {
        let items: Vec<&WorkTask> = tasks
            .iter()
            .filter(|t| f.includes(t.status))
            .copied()
            .collect();
        (!items.is_empty()).then_some((label, items))
    })
    .collect()
}

/// Display ordering rank: things waiting on the user first, then active,
/// then queued, then failed/cancelled/done. Storage order is createdAt
/// ascending; active-first ordering is the UI's job (see state.rs).
fn status_rank(status: WorkTaskStatus) -> u8 {
    match status {
        WorkTaskStatus::AwaitingReview => 0,
        WorkTaskStatus::ChangesRequested => 1,
        WorkTaskStatus::Running => 2,
        WorkTaskStatus::Queued => 3,
        WorkTaskStatus::Failed => 4,
        WorkTaskStatus::Cancelled => 5,
        WorkTaskStatus::Done => 6,
    }
}

/// Sort tasks for display: status rank first, newest first within a rank.
pub fn sort_tasks(tasks: &mut [WorkTask]) {
    tasks.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then(b.updated_at.cmp(&a.updated_at))
            .then(b.created_at.cmp(&a.created_at))
    });
}

/// Short local date+time (`YYYY-MM-DD HH:MM`) for a task's `created_at`,
/// following the `DateTime::from_timestamp_millis` pattern used across the UI.
/// Empty string for non-positive stamps (caller omits the label).
pub fn short_date(epoch_ms: i64) -> String {
    if epoch_ms <= 0 {
        return String::new();
    }
    DateTime::from_timestamp_millis(epoch_ms)
        .map(|dt| {
            let local: DateTime<Local> = dt.into();
            local.format("%Y-%m-%d %H:%M").to_string()
        })
        .unwrap_or_default()
}

pub fn render_projects(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
    win_width_px: f32,
    cx_app: &App,
) -> AnyElement {
    let _ = cx_app;
    if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::GestuBuild) {
        let c_up = ctrl.clone();
        return div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .p(px(GestuSpacing::XL))
            .bg(argb_to_hsla(palette.background))
            .child(
                div()
                    .max_w(px(440.0))
                    .p(px(24.0))
                    .rounded(px(GestuRadius::CARD))
                    .border_1()
                    .border_color(hairline(palette))
                    .bg(argb_to_hsla(palette.surface_container))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.0))
                    .child(icon(
                        IconName::Lock,
                        px(28.0),
                        argb_to_hsla(palette.primary),
                    ))
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_background))
                            .child("Projects & Coding Agents · Gestu Pro"),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(gestu_llm::pro::ProFeature::GestuBuild.locked_message()),
                    )
                    .child(
                        div()
                            .id("projects-pro-upgrade-btn")
                            .cursor_pointer()
                            .mt(px(4.0))
                            .px(px(16.0))
                            .py(px(8.0))
                            .rounded(px(GestuRadius::PILL))
                            .bg(argb_to_hsla(palette.primary))
                            .text_color(argb_to_hsla(palette.on_primary))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .hover(|s| s.opacity(0.90))
                            .on_click(move |_, _, cx| {
                                *crate::turn_runtime::write_recover(
                                    &c_up.active_settings_section,
                                ) = crate::state::SettingsSection::Services;
                                *crate::turn_runtime::write_recover(&c_up.active_route) =
                                    crate::state::AppRoute::Settings;
                                cx.refresh_windows();
                            })
                            .child("Activate Licence or Upgrade"),
                    ),
            )
            .into_any_element();
    }
    let projects = ctrl.projects_snapshot();
    let needs_you = ctrl.needs_you_count();
    let line = hairline(palette);

    let mut root = div()
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(palette.background));

    if needs_you > 0 {
        let sem = GestuSemantics::for_palette(palette);
        let on_close_chip = callbacks.on_review_action.clone();
        root = root.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .px(px(GestuSpacing::XL))
                .pt(px(GestuSpacing::MD))
                .child(
                    div()
                        .id("projects-needs-you")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(sem.status_warn_container))
                        .text_size(px(GestuTypeScale::SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(sem.on_status_warn_container))
                        .on_click(move |_, window, app| {
                            on_close_chip(ReviewUiAction::Close, window, app)
                        })
                        .child(needs_you_chip_text(needs_you)),
                ),
        );
    }

    // Contextual tip bar (S3d): first non-dismissed triggered tip, under
    // the needs-you strip. Projects-only mount this slice.
    let tip_callbacks = crate::ui::tips::TipCallbacks {
        on_open_help: callbacks.on_open_help.clone(),
    };
    if let Some(tip_el) = crate::ui::tips::render_tip_bar(ctrl, palette, &tip_callbacks) {
        root = root.child(
            div()
                .w_full()
                .px(px(GestuSpacing::XL))
                .pt(px(GestuSpacing::SM))
                .child(tip_el),
        );
    }

    if projects.is_empty() {
        return root
            .child(empty_projects(palette, state, callbacks))
            .into_any_element();
    }

    // Per-project task counts for the left-rail badges (snapshots are
    // cheap at this scale; tasks of the selected project are reused below).
    let selected_id = effective_selected_id(&projects, state.selected_project_id.as_deref());
    let mut tasks_by_project: Vec<(String, Vec<WorkTask>)> = Vec::new();
    for project in &projects {
        tasks_by_project.push((project.id.clone(), ctrl.project_tasks_snapshot(&project.id)));
    }
    let task_count = |pid: &str| -> usize {
        tasks_by_project
            .iter()
            .find(|(id, _)| id == pid)
            .map(|(_, t)| t.len())
            .unwrap_or(0)
    };

    // Left column: responsive rail (260px wide -> 210px medium -> 175px narrow).
    let rail_w = if win_width_px < 720.0 {
        175.0
    } else if win_width_px < 940.0 {
        215.0
    } else {
        260.0
    };
    let mut left = div()
        .w(px(rail_w))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(palette.surface_container_low))
        .border_r_1()
        .border_color(line);
    let on_new = callbacks.on_new_project.clone();
    left = left.child(
        div()
            .w_full()
            .px(px(GestuSpacing::MD))
            .py(px(GestuSpacing::CONTROL))
            .border_b_1()
            .border_color(line)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(GestuSpacing::SM))
            .child(
                div()
                    .text_size(px(GestuTypeScale::TITLE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child("Projects"),
            )
            .child(
                div()
                    .id("project-new-btn")
                    .cursor_pointer()
                    .px(px(9.0))
                    .py(px(5.0))
                    .rounded(px(GestuRadius::SMALL))
                    .bg(argb_to_hsla(palette.primary))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(GestuTypeScale::SMALL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_primary))
                    .hover(|s| s.opacity(0.90))
                    .on_click(move |_, _, app| on_new(app))
                    .child(icon(
                        IconName::FolderPlus,
                        px(13.0),
                        argb_to_hsla(palette.on_primary),
                    ))
                    .child("New project"),
            ),
    );
    if let Some(err) = &state.error {
        let notice = div()
            .px(px(GestuSpacing::MD))
            .py(px(GestuSpacing::SM))
            .text_size(px(GestuTypeScale::SMALL))
            .text_color(argb_to_hsla(palette.error))
            .child(err.clone());
        if win_width_px >= 740. {
            left = left.child(notice);
        } else {
            root = root.child(notice);
        }
    }

    let mut rows = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(GestuSpacing::SM))
        .py(px(GestuSpacing::SM))
        .flex()
        .flex_col()
        .gap(px(3.0));
    for project in &projects {
        let is_selected = selected_id.as_deref() == Some(project.id.as_str());
        let count = task_count(&project.id);
        let on_select = callbacks.on_select_project.clone();
        let pid = project.id.clone();
        let mut row = div()
            .id(SharedString::from(format!("project-row-{}", project.id)))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(GestuRadius::CONTROL))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.0))
            .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
            .on_click(move |_, _, app| on_select(pid.clone(), app));
        if is_selected {
            row = row
                .bg(argb_to_hsla(palette.secondary_container))
                .border_1()
                .border_color(argb_alpha(palette.secondary, 0.45));
        }
        let mut row = row
            .child(icon(
                IconName::Folder,
                px(14.0),
                argb_to_hsla(if is_selected {
                    palette.on_secondary_container
                } else {
                    palette.on_surface_variant
                }),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(GestuTypeScale::BODY))
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(argb_to_hsla(if is_selected {
                        palette.on_secondary_container
                    } else {
                        palette.on_background
                    }))
                    .child(project.name.clone()),
            );
        if count > 0 {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .min_w(px(19.0))
                    .h(px(19.0))
                    .px(px(5.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(palette.secondary_container))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(GestuTypeScale::CAPTION))
                    .font_weight(FontWeight::BOLD)
                    .text_color(argb_to_hsla(palette.on_secondary_container))
                    .child(count.to_string()),
            );
        }
        rows = rows.child(row);
    }
    left = left.child(rows);

    // Right column: selected project header, task cards, new-job form.
    let selected = selected_id
        .as_deref()
        .and_then(|id| projects.iter().find(|p| p.id == id));
    let mut right = div().flex_1().min_w_0().h_full().flex().flex_col();
    if let Some(project) = selected {
        let mut tasks = tasks_by_project
            .iter()
            .find(|(id, _)| id == &project.id)
            .map(|(_, t)| t.clone())
            .unwrap_or_default();
        sort_tasks(&mut tasks);

        right = right.child(browser_toolbar(palette, state, callbacks));

        let on_new_job_btn = callbacks.on_toggle_new_job.clone();
        let form_open = state.show_new_job_form;
        right = right.child(
            div()
                .w_full()
                .px(px(GestuSpacing::XL))
                .pt(px(GestuSpacing::LG))
                .pb(px(GestuSpacing::MD))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(GestuSpacing::MD))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(GestuTypeScale::HEADLINE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(project.name.clone()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(GestuTypeScale::SMALL))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                // Display strip: rows stored before the
                                // storage-side normalize still carry `\\?\`.
                                .child(crate::state::strip_verbatim_prefix(&project.root_path)),
                        ),
                )
                .child(
                    div()
                        .id("project-new-job-toggle")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(GestuTypeScale::SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .hover(|s| s.opacity(0.90))
                        .on_click(move |_, _, app| on_new_job_btn(app))
                        .child(icon(
                            IconName::Plus,
                            px(13.0),
                            argb_to_hsla(if form_open {
                                palette.on_primary
                            } else {
                                palette.on_secondary_container
                            }),
                        ))
                        .child("New job")
                        .bg(argb_to_hsla(if form_open {
                            palette.primary
                        } else {
                            palette.secondary_container
                        }))
                        .text_color(argb_to_hsla(if form_open {
                            palette.on_primary
                        } else {
                            palette.on_secondary_container
                        })),
                ),
        );

        let finished_count = tasks.iter().filter(|t| is_finished(t.status)).count();
        let visible_tasks: Vec<&WorkTask> = tasks
            .iter()
            .filter(|t| task_visible(t.status, state.filter))
            .collect();

        let mut task_list = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .px(px(GestuSpacing::XL))
            .pb(px(GestuSpacing::MD))
            .flex()
            .flex_col()
            .gap(px(GestuSpacing::SM));
        if !tasks.is_empty() {
            // Segmented status filter (macOS-style): one quiet control with
            // counts; only the selected segment carries emphasis.
            let on_set_filter = callbacks.on_set_filter.clone();
            let active_filter = state.filter;
            let mut segmented = div()
                .id("project-filter-segments")
                .flex_shrink_1()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(2.0))
                .p(px(2.0))
                .rounded(px(GestuRadius::PILL))
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(line);
            for f in ProjectsFilter::ALL {
                let count = tasks.iter().filter(|t| f.includes(t.status)).count();
                let label = if count > 0 {
                    format!("{} {count}", f.label())
                } else {
                    f.label().to_string()
                };
                let selected = f == active_filter;
                let on_click_filter = on_set_filter.clone();
                let mut seg = div()
                    .id(SharedString::from(format!(
                        "project-filter-{}",
                        f.label().to_ascii_lowercase().replace(' ', "-")
                    )))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(GestuRadius::PILL))
                    .text_size(px(GestuTypeScale::SMALL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .on_click(move |_, _, app| on_click_filter(f, app))
                    .child(label);
                seg = if selected {
                    seg.bg(argb_to_hsla(palette.primary_container))
                        .text_color(argb_to_hsla(palette.on_primary_container))
                } else {
                    seg.text_color(argb_to_hsla(palette.on_surface_variant))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                };
                segmented = segmented.child(seg);
            }
            let mut header_row = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .items_center()
                .child(segmented);
            if finished_count > 0 {
                let on_clear = callbacks.on_clear_finished.clone();
                let pid_clear = project.id.clone();
                let clear_pending = state.clear_finished_pending;
                header_row = header_row.child(div().flex_1()).child(
                    div()
                        .id("project-clear-finished")
                        .when(!clear_pending, |el| el.cursor_pointer())
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary_container))
                        .text_size(px(GestuTypeScale::SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary_container))
                        .hover(|s| s.opacity(0.90))
                        .on_click(move |_, _, app| {
                            if !clear_pending {
                                on_clear(pid_clear.clone(), app)
                            }
                        })
                        .child(if clear_pending {
                            CLEARING_FINISHED_LABEL
                        } else {
                            CLEAR_FINISHED_LABEL
                        }),
                );
            }
            task_list = task_list.child(header_row);
        }
        if tasks.is_empty() {
            task_list = task_list.child(
                div()
                    .text_size(px(GestuTypeScale::SMALL))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(EMPTY_TASKS_TEXT),
            );
        } else if visible_tasks.is_empty() {
            let empty_text = match state.filter {
                ProjectsFilter::NeedsReview => NO_CURRENT_JOBS_TEXT,
                ProjectsFilter::Working => "Nothing working right now.",
                ProjectsFilter::Failed => "No failed jobs.",
                ProjectsFilter::Finished => "No finished jobs yet.",
                ProjectsFilter::All => NO_CURRENT_JOBS_TEXT,
            };
            task_list = task_list.child(
                div()
                    .text_size(px(GestuTypeScale::SMALL))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(empty_text),
            );
        }
        if state.filter == ProjectsFilter::All {
            for (label, group) in project_task_groups(&visible_tasks) {
                task_list = task_list.child(
                    div()
                        .pt(px(GestuSpacing::SM))
                        .text_size(px(GestuTypeScale::SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(label),
                );
                for task in &group {
                    task_list = task_list.child(task_card(ctrl, palette, task, callbacks));
                }
            }
        } else {
            for task in &visible_tasks {
                task_list = task_list.child(task_card(ctrl, palette, task, callbacks));
            }
        }
        // S7b: Scheduled section below the task list (same scroll
        // column; hidden with the list in Browser/Review views).
        task_list = task_list.child(scheduled_section(
            ctrl,
            palette,
            state,
            callbacks,
            &project.id,
        ));
        let review_task = state
            .review_task_id
            .as_deref()
            .and_then(|rid| tasks.iter().find(|t| t.id == rid));
        // Main column: the Review view when a job is open, else the
        // task list + new-job form.
        let main_content: AnyElement = if let Some(task) = review_task {
            review_view(ctrl, palette, state, callbacks, task).into_any_element()
        } else if state.show_new_job_form {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(task_list)
                .child(new_job_form(palette, state, callbacks))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(task_list)
                .into_any_element()
        };
        if state.browser_open {
            // The Browser gets its own adjustable RIGHT pane beside the
            // main content (job list / review stay usable on the left),
            // split by a drag divider like the harness preview. It
            // collapses when deselected: toggling it off hides eagerly,
            // and any other unmount (route switch, covered frame) is
            // caught by browser_pane's stale-report detection.
            let mut browser_col = div()
                .w(px(state.browser_pane_width))
                .flex_shrink_1()
                .min_w(px(BROWSER_PANE_MIN_WIDTH))
                .min_h_0()
                .flex()
                .flex_col();
            if browser_hint_visible(ctrl) {
                browser_col = browser_col.child(browser_hint(ctrl, palette));
            }
            browser_col = browser_col.child(browser_view(ctrl, palette, state, callbacks));
            let drag_start = callbacks.on_browser_drag_start.clone();
            let drag_move = callbacks.on_browser_drag_move.clone();
            let drag_end_move = callbacks.on_browser_drag_end.clone();
            let drag_end_up = callbacks.on_browser_drag_end.clone();
            let drag_end_out = callbacks.on_browser_drag_end.clone();
            let hover_line = argb_alpha(palette.secondary, 0.35);
            right = right.child(
                div()
                    .id("project-browser-split")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .on_mouse_move(move |ev, _, cx| {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            drag_end_move(cx);
                        } else {
                            drag_move(f32::from(ev.position.x), cx);
                        }
                    })
                    .on_mouse_up(MouseButton::Left, move |_, _, cx| drag_end_up(cx))
                    .on_mouse_up_out(MouseButton::Left, move |_, _, cx| drag_end_out(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(240.0))
                            .flex()
                            .flex_col()
                            .child(main_content),
                    )
                    .child(
                        div()
                            .id("project-browser-divider")
                            .w(px(16.0))
                            .flex_shrink_0()
                            .h_full()
                            .flex()
                            .flex_row()
                            .justify_center()
                            .cursor_col_resize()
                            .hover(move |s| s.bg(hover_line))
                            .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                                drag_start(f32::from(ev.position.x), cx);
                                cx.stop_propagation();
                            })
                            .child(div().w(px(1.0)).h_full().flex_shrink_0().bg(line)),
                    )
                    .child(browser_col),
            );
        } else {
            right = right.child(main_content);
        }
    }

    // The Chat project picker carries the same selection and creation actions in narrow panels.
    root.child(
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row()
            .when(win_width_px >= 740., |row| row.child(left))
            .child(right),
    )
    .into_any_element()
}

/// S4: is the one-time browser hint still un-dismissed for this profile?
fn browser_hint_visible(ctrl: &AppController) -> bool {
    !ctrl
        .settings
        .dismissed_tips()
        .iter()
        .any(|t| t == BROWSER_HINT_ID)
}

/// S4: compact toolbar row above the right column; toggles the Browser
/// view (which replaces the task-list area). State lives in the shell.
fn browser_toolbar(
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let on_toggle = callbacks.on_toggle_browser.clone();
    let mut btn = div()
        .id("project-browser-toggle")
        .cursor_pointer()
        .flex_shrink_0()
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .text_size(px(GestuTypeScale::SMALL))
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|s| s.opacity(0.90))
        .on_click(move |_, window, app| on_toggle(window, app))
        .child(icon(
            IconName::Globe,
            px(13.0),
            argb_to_hsla(if state.browser_open {
                palette.on_primary
            } else {
                palette.on_secondary_container
            }),
        ))
        .child(BROWSER_TOGGLE_LABEL);
    btn = if state.browser_open {
        btn.bg(argb_to_hsla(palette.primary))
            .text_color(argb_to_hsla(palette.on_primary))
    } else {
        btn.bg(argb_to_hsla(palette.secondary_container))
            .text_color(argb_to_hsla(palette.on_secondary_container))
    };
    div()
        .w_full()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .px(px(GestuSpacing::XL))
        .pt(px(GestuSpacing::MD))
        .child(btn)
        .into_any_element()
}

/// S4: one-time dismissible hint under the toolbar (first browser open
/// per profile; persists via settings `tip.browser_first`).
fn browser_hint(ctrl: &Arc<AppController>, palette: &GestuPalette) -> AnyElement {
    let ctrl_dismiss = ctrl.clone();
    div()
        .id("project-browser-hint")
        .w_full()
        .flex_shrink_0()
        .mx(px(GestuSpacing::XL))
        .mt(px(GestuSpacing::SM))
        .px(px(GestuSpacing::MD))
        .py(px(GestuSpacing::SM))
        .rounded(px(GestuRadius::CONTROL))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::SM))
        .child(icon(
            IconName::Info,
            px(14.0),
            argb_to_hsla(palette.primary),
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(GestuTypeScale::SMALL))
                .line_height(px(17.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(BROWSER_HINT_TEXT),
        )
        .child(
            div()
                .id("project-browser-hint-dismiss")
                .cursor_pointer()
                .flex_shrink_0()
                .w(px(24.0))
                .h(px(24.0))
                .rounded(px(GestuRadius::SMALL))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(move |_, _, app| {
                    ctrl_dismiss.settings.dismiss_tip(BROWSER_HINT_ID);
                    app.refresh_windows();
                })
                .child(icon(
                    IconName::X,
                    px(12.0),
                    argb_to_hsla(palette.on_surface_variant),
                )),
        )
        .into_any_element()
}

fn browser_icon_btn(
    id: &'static str,
    icon_name: IconName,
    palette: &GestuPalette,
    on_click: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(28.0))
        .h(px(28.0))
        .rounded(px(GestuRadius::SMALL))
        .flex()
        .items_center()
        .justify_center()
        .text_color(argb_to_hsla(palette.on_surface_variant))
        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
        .on_click(move |_, window, app| on_click(window, app))
        .child(icon(
            icon_name,
            px(15.0),
            argb_to_hsla(palette.on_surface_variant),
        ))
        .into_any_element()
}

/// S4: GPUI browser chrome (back/forward/reload, address bar, Design
/// Mode toggle, open-external) over the native pane placeholder. The
/// placeholder's canvas reports its rect to `browser_pane` each frame;
/// the owned WebView2 window is placed over it by the host thread.
/// (Lucide `Crosshair` is not in Gestu's curated icon set — `Compass`
/// stands in for the picker toggle in v1.)
fn browser_view(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let design_on = ctrl.browser_design_mode.load(Ordering::SeqCst);
    let line = hairline(palette);
    let ctrl_design = ctrl.clone();

    let mut design_btn = div()
        .id("project-browser-design-toggle")
        .cursor_pointer()
        .flex_shrink_0()
        .px(px(9.0))
        .h(px(28.0))
        .rounded(px(GestuRadius::SMALL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .text_size(px(GestuTypeScale::SMALL))
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|s| s.opacity(0.90))
        .on_click(move |_, _, app| {
            let on = !ctrl_design.browser_design_mode.load(Ordering::SeqCst);
            ctrl_design.browser_design_mode.store(on, Ordering::SeqCst);
            crate::browser_pane::set_design_mode(on);
            app.refresh_windows();
        })
        .child(icon(
            IconName::Compass,
            px(14.0),
            argb_to_hsla(if design_on {
                palette.on_primary
            } else {
                palette.on_surface_variant
            }),
        ))
        .child(if design_on {
            DESIGN_MODE_ON_LABEL
        } else {
            DESIGN_MODE_OFF_LABEL
        });
    design_btn = if design_on {
        design_btn
            .bg(argb_to_hsla(palette.primary))
            .text_color(argb_to_hsla(palette.on_primary))
    } else {
        design_btn
            .border_1()
            .border_color(line)
            .text_color(argb_to_hsla(palette.on_surface_variant))
    };

    // S4b: pop out / dock toggle, styled like the Design Mode button
    // beside it (icon + text; primary fill while popped).
    let popped = state.browser_popped;
    let on_pop_toggle = callbacks.on_pop_out_toggle.clone();
    let mut pop_btn = div()
        .id("project-browser-pop-toggle")
        .cursor_pointer()
        .flex_shrink_0()
        .px(px(9.0))
        .h(px(28.0))
        .rounded(px(GestuRadius::SMALL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .text_size(px(GestuTypeScale::SMALL))
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|s| s.opacity(0.90))
        .on_click(move |_, window, app| on_pop_toggle(window, app))
        .child(icon(
            browser_pop_toggle_icon(popped),
            px(14.0),
            argb_to_hsla(if popped {
                palette.on_primary
            } else {
                palette.on_surface_variant
            }),
        ))
        .child(browser_pop_toggle_label(popped));
    pop_btn = if popped {
        pop_btn
            .bg(argb_to_hsla(palette.primary))
            .text_color(argb_to_hsla(palette.on_primary))
    } else {
        pop_btn
            .border_1()
            .border_color(line)
            .text_color(argb_to_hsla(palette.on_surface_variant))
    };

    let bstate = crate::browser_pane::snapshot_state();
    let prof_ui = crate::turn_runtime::lock_recover(&ctrl.browser_profile_ui).clone();
    let active_prof_id = bstate.active_profile_id.clone();
    let active_prof_tabs: Vec<crate::browser_pane::BrowserTabInfo> = bstate
        .tabs
        .iter()
        .filter(|t| t.profile_id == active_prof_id)
        .cloned()
        .collect();
    let has_subagent_profiles = bstate
        .profiles
        .iter()
        .any(|p| p.id != crate::browser_pane::DEFAULT_PROFILE_ID && p.is_subagent);
    let can_purge_active = active_prof_id != crate::browser_pane::DEFAULT_PROFILE_ID;

    let ctrl_new_prof = ctrl.clone();
    let ctrl_create_prof = ctrl.clone();
    let ctrl_cancel_prof = ctrl.clone();
    let prof_input_create = state.browser_profile_name.clone();
    let ctrl_purge_req = ctrl.clone();
    let active_prof_for_purge = active_prof_id.clone();
    let ctrl_purge_subs_req = ctrl.clone();

    let profile_bar = div()
        .w_full()
        .flex_shrink_0()
        .px(px(GestuSpacing::XL))
        .pt(px(GestuSpacing::SM))
        .pb(px(4.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .children(bstate.profiles.iter().map(|p| {
            let pid = p.id.clone();
            let is_active = p.id == active_prof_id;
            let ctrl_sw = ctrl.clone();
            let label_text = if p.tab_count > 0 {
                format!("{} ({})", p.label, p.tab_count)
            } else {
                p.label.clone()
            };
            let mut pill = div()
                .id(SharedString::from(format!("browser-prof-{}", p.id)))
                .cursor_pointer()
                .px(px(8.0))
                .h(px(24.0))
                .rounded(px(GestuRadius::SMALL))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .hover(|s| s.opacity(0.90))
                .on_click(move |_, _, app| {
                    {
                        let mut ui = crate::turn_runtime::lock_recover(&ctrl_sw.browser_profile_ui);
                        ui.pending_purge = None;
                        ui.error = None;
                    }
                    crate::browser_pane::switch_profile(&pid);
                    app.refresh_windows();
                })
                .child(icon(
                    if p.is_subagent {
                        IconName::Bot
                    } else {
                        IconName::User
                    },
                    px(12.0),
                    argb_to_hsla(if is_active {
                        palette.on_primary
                    } else {
                        palette.on_surface_variant
                    }),
                ))
                .child(label_text);
            pill = if is_active {
                pill.bg(argb_to_hsla(palette.primary))
                    .text_color(argb_to_hsla(palette.on_primary))
            } else {
                pill.bg(argb_to_hsla(palette.surface_container))
                    .border_1()
                    .border_color(line)
                    .text_color(argb_to_hsla(palette.on_surface_variant))
            };
            pill
        }))
        .child(
            div()
                .id("browser-prof-new-toggle")
                .cursor_pointer()
                .px(px(7.0))
                .h(px(24.0))
                .rounded(px(GestuRadius::SMALL))
                .border_1()
                .border_color(line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(move |_, _, app| {
                    let mut ui =
                        crate::turn_runtime::lock_recover(&ctrl_new_prof.browser_profile_ui);
                    ui.show_new_profile = !ui.show_new_profile;
                    ui.pending_purge = None;
                    ui.error = None;
                    app.refresh_windows();
                })
                .child(icon(
                    IconName::Plus,
                    px(12.0),
                    argb_to_hsla(palette.on_surface_variant),
                ))
                .child("Profile"),
        )
        .when(prof_ui.show_new_profile, |el| {
            el.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .w(px(140.0))
                            .h(px(24.0))
                            .px(px(7.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.surface_container))
                            .border_1()
                            .border_color(argb_to_hsla(palette.primary))
                            .flex()
                            .items_center()
                            .child(
                                Input::new(&state.browser_profile_name)
                                    .appearance(false)
                                    .bordered(false),
                            ),
                    )
                    .child(
                        div()
                            .id("browser-prof-create-submit")
                            .cursor_pointer()
                            .px(px(8.0))
                            .h(px(24.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.primary))
                            .text_color(argb_to_hsla(palette.on_primary))
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .on_click(move |_, window, app| {
                                let raw = prof_input_create.read(app).value().to_string();
                                match crate::browser_pane::create_profile(&raw, Some(raw.trim())) {
                                    Ok(_) => {
                                        let mut ui = crate::turn_runtime::lock_recover(
                                            &ctrl_create_prof.browser_profile_ui,
                                        );
                                        ui.show_new_profile = false;
                                        ui.error = None;
                                        prof_input_create.update(app, |st, c| {
                                            st.set_value(String::new(), window, c)
                                        });
                                    }
                                    Err(err) => {
                                        let mut ui = crate::turn_runtime::lock_recover(
                                            &ctrl_create_prof.browser_profile_ui,
                                        );
                                        ui.error = Some(err);
                                    }
                                }
                                app.refresh_windows();
                            })
                            .child("Create"),
                    )
                    .child(
                        div()
                            .id("browser-prof-create-cancel")
                            .cursor_pointer()
                            .px(px(6.0))
                            .h(px(24.0))
                            .rounded(px(GestuRadius::SMALL))
                            .border_1()
                            .border_color(line)
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .on_click(move |_, _, app| {
                                let mut ui = crate::turn_runtime::lock_recover(
                                    &ctrl_cancel_prof.browser_profile_ui,
                                );
                                ui.show_new_profile = false;
                                ui.error = None;
                                app.refresh_windows();
                            })
                            .child("Cancel"),
                    ),
            )
        })
        .when(can_purge_active, |el| {
            el.child(
                div()
                    .id("browser-prof-purge-request")
                    .cursor_pointer()
                    .px(px(7.0))
                    .h(px(24.0))
                    .rounded(px(GestuRadius::SMALL))
                    .bg(argb_to_hsla(palette.error_container))
                    .text_color(argb_to_hsla(palette.on_error_container))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .hover(|s| s.opacity(0.90))
                    .on_click(move |_, _, app| {
                        let mut ui =
                            crate::turn_runtime::lock_recover(&ctrl_purge_req.browser_profile_ui);
                        ui.show_new_profile = false;
                        ui.error = None;
                        ui.pending_purge = Some(crate::state::BrowserPurgeConfirmTarget::Profile(
                            active_prof_for_purge.clone(),
                        ));
                        app.refresh_windows();
                    })
                    .child(icon(
                        IconName::Trash,
                        px(12.0),
                        argb_to_hsla(palette.on_error_container),
                    ))
                    .child("Purge profile"),
            )
        })
        .when(has_subagent_profiles, |el| {
            el.child(
                div()
                    .id("browser-prof-purge-subagents-request")
                    .cursor_pointer()
                    .px(px(7.0))
                    .h(px(24.0))
                    .rounded(px(GestuRadius::SMALL))
                    .border_1()
                    .border_color(argb_alpha(palette.error, 0.45))
                    .text_color(argb_to_hsla(palette.error))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.5))
                    .hover(|s| s.bg(argb_to_hsla(palette.error_container)))
                    .on_click(move |_, _, app| {
                        let mut ui = crate::turn_runtime::lock_recover(
                            &ctrl_purge_subs_req.browser_profile_ui,
                        );
                        ui.show_new_profile = false;
                        ui.error = None;
                        ui.pending_purge =
                            Some(crate::state::BrowserPurgeConfirmTarget::AllSubagents);
                        app.refresh_windows();
                    })
                    .child(icon(IconName::Trash, px(12.0), argb_to_hsla(palette.error)))
                    .child("Purge agent profiles"),
            )
        })
        .when_some(prof_ui.error.clone(), |el, err_msg| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .text_color(argb_to_hsla(palette.error))
                    .child(err_msg),
            )
        });

    let purge_confirm_banner = prof_ui.pending_purge.clone().map(|target| {
        let desc = match &target {
            crate::state::BrowserPurgeConfirmTarget::Profile(pid) => format!(
                "Destructive action: permanently delete cookies, logins, and WebView2 data for profile '{pid}'?"
            ),
            crate::state::BrowserPurgeConfirmTarget::AllSubagents => {
                "Destructive action: permanently delete all ephemeral subagent browser profiles (sub-*) and their saved data?"
                    .to_string()
            }
        };
        let ctrl_ok = ctrl.clone();
        let ctrl_no = ctrl.clone();
        let target_ok = target.clone();
        div()
            .w_full()
            .flex_shrink_0()
            .px(px(GestuSpacing::XL))
            .pb(px(4.0))
            .child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(GestuRadius::SMALL))
                    .bg(argb_to_hsla(palette.error_container))
                    .border_1()
                    .border_color(argb_to_hsla(palette.error))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_error_container))
                            .child(icon(
                                IconName::TriangleAlert,
                                px(14.0),
                                argb_to_hsla(palette.on_error_container),
                            ))
                            .child(desc),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("browser-prof-purge-confirm")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .h(px(24.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(argb_to_hsla(palette.error))
                                    .text_color(argb_to_hsla(palette.on_error))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .hover(|s| s.opacity(0.90))
                                    .on_click(move |_, _, app| {
                                        {
                                            let mut ui = crate::turn_runtime::lock_recover(
                                                &ctrl_ok.browser_profile_ui,
                                            );
                                            ui.pending_purge = None;
                                        }
                                        match &target_ok {
                                            crate::state::BrowserPurgeConfirmTarget::Profile(p) => {
                                                crate::browser_pane::purge_profile_ui(p);
                                            }
                                            crate::state::BrowserPurgeConfirmTarget::AllSubagents => {
                                                crate::browser_pane::purge_subagent_profiles_ui();
                                            }
                                        }
                                        app.refresh_windows();
                                    })
                                    .child("Confirm Purge"),
                            )
                            .child(
                                div()
                                    .id("browser-prof-purge-cancel")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .h(px(24.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .border_1()
                                    .border_color(argb_to_hsla(palette.on_error_container))
                                    .text_color(argb_to_hsla(palette.on_error_container))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .on_click(move |_, _, app| {
                                        let mut ui = crate::turn_runtime::lock_recover(
                                            &ctrl_no.browser_profile_ui,
                                        );
                                        ui.pending_purge = None;
                                        app.refresh_windows();
                                    })
                                    .child("Cancel"),
                            ),
                    ),
            )
    });

    let tab_strip = div()
        .w_full()
        .flex_shrink_0()
        .px(px(GestuSpacing::XL))
        .pb(px(4.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(5.0))
        .children(active_prof_tabs.iter().map(|tab| {
            let tid_sw = tab.id.clone();
            let tid_close = tab.id.clone();
            let is_active = tab.active;
            let short_title: String = if tab.title.chars().count() > 26 {
                let mut s: String = tab.title.chars().take(25).collect();
                s.push('\u{2026}');
                s
            } else {
                tab.title.clone()
            };
            let mut pill = div()
                .id(SharedString::from(format!("browser-tab-{}", tab.id)))
                .cursor_pointer()
                .px(px(8.0))
                .h(px(26.0))
                .max_w(px(210.0))
                .rounded(px(GestuRadius::SMALL))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .text_size(px(12.0))
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .on_click(move |_, _, app| {
                    crate::browser_pane::switch_tab(&tid_sw);
                    app.refresh_windows();
                })
                .child(icon(
                    IconName::Globe,
                    px(12.0),
                    argb_to_hsla(if is_active {
                        palette.primary
                    } else {
                        palette.on_surface_variant
                    }),
                ))
                .child(div().min_w_0().overflow_hidden().child(short_title))
                .child(
                    div()
                        .id(SharedString::from(format!("browser-tab-close-{}", tab.id)))
                        .cursor_pointer()
                        .w(px(18.0))
                        .h(px(18.0))
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_highest)))
                        .on_click(move |_, _, app| {
                            crate::browser_pane::close_tab(&tid_close);
                            app.refresh_windows();
                        })
                        .child(icon(
                            IconName::X,
                            px(11.0),
                            argb_to_hsla(palette.on_surface_variant),
                        )),
                );
            pill = if is_active {
                pill.bg(argb_to_hsla(palette.surface_container_high))
                    .border_1()
                    .border_color(argb_to_hsla(palette.primary))
                    .text_color(argb_to_hsla(palette.on_background))
            } else {
                pill.bg(argb_to_hsla(palette.surface_container))
                    .border_1()
                    .border_color(line)
                    .text_color(argb_to_hsla(palette.on_surface_variant))
            };
            pill
        }))
        .child(
            div()
                .id("browser-tab-new")
                .cursor_pointer()
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(GestuRadius::SMALL))
                .border_1()
                .border_color(line)
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(|_, _, app| {
                    crate::browser_pane::new_tab(None);
                    app.refresh_windows();
                })
                .child(icon(
                    IconName::Plus,
                    px(13.0),
                    argb_to_hsla(palette.on_surface_variant),
                )),
        );

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(profile_bar)
        .when_some(purge_confirm_banner, |el, banner| el.child(banner))
        .child(tab_strip)
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(GestuSpacing::XL))
                .py(px(GestuSpacing::SM))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GestuSpacing::SM))
                .child(browser_icon_btn(
                    "project-browser-back",
                    IconName::ChevronLeft,
                    palette,
                    Arc::new(|_, app| {
                        crate::browser_pane::back();
                        app.refresh_windows();
                    }),
                ))
                .child(browser_icon_btn(
                    "project-browser-forward",
                    IconName::ChevronRight,
                    palette,
                    Arc::new(|_, app| {
                        crate::browser_pane::forward();
                        app.refresh_windows();
                    }),
                ))
                .child(browser_icon_btn(
                    "project-browser-reload",
                    IconName::RefreshCw,
                    palette,
                    Arc::new(|_, app| {
                        crate::browser_pane::reload();
                        app.refresh_windows();
                    }),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(28.0))
                        .px(px(10.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .flex()
                        .items_center()
                        .child(
                            Input::new(&state.browser_address)
                                .appearance(false)
                                .bordered(false),
                        ),
                )
                .child(design_btn)
                .child(pop_btn)
                .child(browser_icon_btn(
                    "project-browser-external",
                    IconName::ExternalLink,
                    palette,
                    Arc::new(|_, app| {
                        let url = crate::browser_pane::current_url();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            app.open_url(&url);
                        }
                    }),
                )),
        )
        .child(
            // Placeholder the native pane is placed over (canvas reports
            // the rect each frame — pattern from inline_widget::inline_area).
            div()
                .flex_1()
                .min_h_0()
                .mx(px(GestuSpacing::XL))
                .mb(px(GestuSpacing::MD))
                .rounded(px(GestuRadius::CARD))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .child(
                    gpui_kit::canvas(
                        |bounds, window, _cx| crate::browser_pane::report(bounds, window),
                        |_, _, _, _| {},
                    )
                    .size_full(),
                ),
        )
        .into_any_element()
}

/// S5: status chip colors (shared by the task card and the review header).
fn status_chip_colors(palette: &GestuPalette, status: WorkTaskStatus) -> (u32, u32) {
    let sem = GestuSemantics::for_palette(palette);
    match status_tone(status) {
        StatusTone::Muted => (palette.surface_container_high, palette.on_surface_variant),
        StatusTone::Info => (sem.status_info_container, sem.on_status_info_container),
        StatusTone::Warn => (sem.status_warn_container, sem.on_status_warn_container),
        StatusTone::Ok => (sem.status_ok_container, sem.on_status_ok_container),
        StatusTone::Error => (palette.error_container, palette.on_error_container),
    }
}

fn annotation_anchor_key(path: &str, line: i64, side: &str) -> String {
    format!("{path}\n{line}\n{side}")
}

fn line_side(kind: ReviewLineKind) -> Option<&'static str> {
    match kind {
        ReviewLineKind::Added => Some("right"),
        ReviewLineKind::Removed => Some("left"),
        ReviewLineKind::Context => None,
    }
}

fn annotation_card(
    palette: &GestuPalette,
    ann: &ReviewAnnotation,
    editable: bool,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let mut card = div()
        .id(SharedString::from(format!(
            "project-review-note-{}",
            ann.id
        )))
        .w_full()
        .mx(px(GestuSpacing::XL))
        .my(px(2.0))
        .px(px(GestuSpacing::MD))
        .py(px(GestuSpacing::SM))
        .rounded(px(GestuRadius::CONTROL))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::SM))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.0))
                .text_color(argb_to_hsla(palette.on_background))
                .child(ann.body.clone()),
        );
    if editable {
        let on_review = callbacks.on_review_action.clone();
        let aid = ann.id.clone();
        card = card.child(
            div()
                .id(SharedString::from(format!(
                    "project-review-resolve-{}",
                    ann.id
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .w(px(24.0))
                .h(px(24.0))
                .rounded(px(GestuRadius::SMALL))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(move |_, window, app| {
                    on_review(ReviewUiAction::Resolve(aid.clone()), window, app)
                })
                .child(icon(
                    IconName::X,
                    px(12.0),
                    argb_to_hsla(palette.on_surface_variant),
                )),
        );
    }
    card.into_any_element()
}

/// S10: walkthrough summary line for the Review view header strip —
/// computed from the parsed diff + task fields (no LLM call).
pub fn review_summary_line(files: &[ReviewFile], task: &WorkTask) -> String {
    let n = files.len();
    let adds: usize = files.iter().map(|f| f.additions).sum();
    let dels: usize = files.iter().map(|f| f.deletions).sum();
    let mut parts: Vec<String> = vec![if n == 1 {
        "1 file changed".into()
    } else {
        format!("{n} files changed")
    }];
    if adds > 0 || dels > 0 {
        parts.push(format!("+{adds} -{dels}"));
    }
    let dur_ms = (task.updated_at - task.created_at).max(0);
    if dur_ms > 0 {
        parts.push(crate::ui::activity::format_duration_ms(dur_ms));
    }
    if let Some(p) = &task.safety_preset {
        if !p.is_empty() {
            parts.push(preset_label_for_id(p).unwrap_or(p).to_string());
        }
    }
    parts.join(" · ")
}

/// S5: the Review view. Replaces the task-list area in the right column:
/// back + title + status chip header, a single scroll column of file
/// sections (file row with +/- counts, then hunks), inline annotation
/// composer/cards under +/- lines, and (AwaitingReview only) the
/// Keep / Ask / Undo action bar.
fn review_view(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
    task: &WorkTask,
) -> AnyElement {
    let sem = GestuSemantics::for_palette(palette);
    let line = hairline(palette);
    let editable = task.status == WorkTaskStatus::AwaitingReview;
    let on_close = callbacks.on_review_action.clone();
    let on_harness = callbacks.on_review_action.clone();
    let harness_cid = task.conversation_id.clone();
    let (chip_bg, chip_fg) = status_chip_colors(palette, task.status);

    let mut root = div().flex_1().min_h_0().w_full().flex().flex_col();
    // Tracked focus so the shell's capture_key_down (Esc → back to jobs)
    // receives keys while the review is open with no input focused.
    if let Some(handle) = &state.review_focus {
        root = root.track_focus(handle);
    }
    root = root.child(
        div()
            .w_full()
            .flex_shrink_0()
            .px(px(GestuSpacing::XL))
            .py(px(GestuSpacing::SM))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(GestuSpacing::MD))
            .child(
                div()
                    .id("project-review-back")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(palette.secondary_container))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_secondary_container))
                    .hover(|s| s.opacity(0.90))
                    .on_click(move |_, window, app| on_close(ReviewUiAction::Close, window, app))
                    .child(REVIEW_BACK_LABEL),
            )
            .when(harness_cid.is_some(), move |el| {
                let cid = harness_cid.clone().unwrap_or_default();
                el.child(
                    div()
                        .id("project-review-harness")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::PILL))
                        .border_1()
                        .border_color(line)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                        .on_click(move |_, window, app| {
                            on_harness(
                                ReviewUiAction::OpenInHarness {
                                    conversation_id: cid.clone(),
                                },
                                window,
                                app,
                            )
                        })
                        .child(OPEN_IN_HARNESS_LABEL),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(task.title.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(chip_bg))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(chip_fg))
                    .child(AppController::dispatch_status_label(&task.status)),
            ),
    );

    if let Some(err) = &state.review_error {
        root = root.child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(GestuSpacing::XL))
                .pb(px(GestuSpacing::SM))
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.error))
                .child(err.clone()),
        );
    }

    let annotations = ctrl.list_review_annotations(&task.id);
    let unresolved: Vec<&ReviewAnnotation> = annotations.iter().filter(|a| !a.resolved).collect();

    let mut body = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(GestuSpacing::XL))
        .pb(px(GestuSpacing::MD))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::LG));

    let worktree_root = ctrl.review_worktree_path(&task.id);

    match ctrl.task_review_diff(&task.id) {
        Err(e) => {
            body = body.child(
                div()
                    .text_size(px(GestuTypeScale::SMALL))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(e),
            );
        }
        Ok(diff) => {
            // Anchors present in this diff, for orphan detection below.
            let mut anchors: HashSet<String> = HashSet::new();
            for file in &diff.files {
                for hunk in &file.hunks {
                    for l in &hunk.lines {
                        if let Some(side) = line_side(l.kind) {
                            let n = l.new_lineno.or(l.old_lineno);
                            if let Some(n) = n {
                                anchors.insert(annotation_anchor_key(
                                    &file.path,
                                    i64::from(n),
                                    side,
                                ));
                            }
                        }
                    }
                }
            }

            if !diff.files.is_empty() {
                body = body.child(
                    div()
                        .text_size(px(GestuTypeScale::SMALL))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(review_summary_line(&diff.files, task)),
                );
            }

            for file in &diff.files {
                let mut section = div().w_full().flex().flex_col().gap(px(2.0));
                // Right-click reveals the file in Explorer (absolute
                // path in the job worktree; deleted files simply have
                // nothing to select and Explorer still opens).
                let reveal_path = worktree_root
                    .as_ref()
                    .map(|root| root.join(&file.path).to_string_lossy().into_owned());
                // File row: name + counts / New chip / Binary file.
                let mut file_row = div()
                    .id(SharedString::from(format!(
                        "project-review-file-{}",
                        file.path
                    )))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(GestuSpacing::SM))
                    .on_mouse_down(MouseButton::Right, move |_, _, _| {
                        if let Some(p) = &reveal_path {
                            let _ = crate::ui::chat::reveal_in_explorer(p);
                        }
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family("JetBrains Mono")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_background))
                            .child(file.path.clone()),
                    );
                if file.is_binary {
                    file_row = file_row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(REVIEW_BINARY_LABEL),
                    );
                } else {
                    if file.is_new {
                        file_row = file_row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(sem.status_ok_container))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(sem.on_status_ok_container))
                                .child(REVIEW_NEW_LABEL),
                        );
                    }
                    file_row = file_row
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family("JetBrains Mono")
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(sem.status_ok))
                                .child(format!("+{}", file.additions)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family("JetBrains Mono")
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.error))
                                .child(format!("-{}", file.deletions)),
                        );
                }
                section = section.child(file_row);

                let mut file_body = div().w_full().flex().flex_col();
                for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                    if !hunk.header.is_empty() {
                        file_body = file_body.child(
                            div()
                                .w_full()
                                .px(px(GestuSpacing::SM))
                                .py(px(3.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .font_family("JetBrains Mono")
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(hunk.header.clone()),
                        );
                    }
                    for l in &hunk.lines {
                        let side = line_side(l.kind);
                        let lineno = l.new_lineno.or(l.old_lineno);
                        let (bg, fg) = match l.kind {
                            ReviewLineKind::Added => (
                                argb_alpha(sem.status_ok_container, 0.55),
                                argb_to_hsla(palette.on_background),
                            ),
                            ReviewLineKind::Removed => (
                                argb_alpha(palette.error_container, 0.55),
                                argb_to_hsla(palette.on_background),
                            ),
                            ReviewLineKind::Context => (
                                argb_to_hsla(palette.background),
                                argb_to_hsla(palette.on_background),
                            ),
                        };
                        let sign = match l.kind {
                            ReviewLineKind::Added => "+",
                            ReviewLineKind::Removed => "-",
                            ReviewLineKind::Context => " ",
                        };
                        let gutter = |n: Option<u32>| -> String {
                            n.map(|v| v.to_string()).unwrap_or_default()
                        };
                        let mut row = div()
                            .id(SharedString::from(format!(
                                "project-review-line-{}-{}-{}-{}",
                                file.path,
                                hunk_idx,
                                l.old_lineno.unwrap_or(0),
                                l.new_lineno.unwrap_or(0)
                            )))
                            .w_full()
                            .min_w_0()
                            .px(px(GestuSpacing::SM))
                            .py(px(1.0))
                            .bg(bg)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(GestuSpacing::SM))
                            .font_family("JetBrains Mono")
                            .text_size(px(11.5))
                            .text_color(fg)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(44.0))
                                    .text_right()
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(gutter(l.old_lineno)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(44.0))
                                    .text_right()
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(gutter(l.new_lineno)),
                            )
                            .child(div().flex_shrink_0().child(sign))
                            .child(div().flex_1().min_w_0().whitespace_normal().child(
                                if l.content.is_empty() {
                                    " ".to_string()
                                } else {
                                    l.content.clone()
                                },
                            ));
                        let target_here = match (side, lineno) {
                            (Some(s), Some(n)) => Some(AnnotationTarget {
                                path: file.path.clone(),
                                line: i64::from(n),
                                side: s.to_string(),
                            }),
                            _ => None,
                        };
                        if editable {
                            if let (Some(t), Some(s)) = (&target_here, side) {
                                let on_review = callbacks.on_review_action.clone();
                                let t = t.clone();
                                row = row.cursor_pointer().on_click(move |_, window, app| {
                                    on_review(
                                        ReviewUiAction::Line {
                                            path: t.path.clone(),
                                            line: t.line,
                                            side: s.to_string(),
                                        },
                                        window,
                                        app,
                                    )
                                });
                            }
                        }
                        file_body = file_body.child(row);

                        // Inline composer under the targeted line.
                        if editable
                            && state.annotation_target.as_ref() == target_here.as_ref()
                            && target_here.is_some()
                        {
                            if let Some(input_ent) = &state.annotation_input {
                                let on_review = callbacks.on_review_action.clone();
                                let tid = task.id.clone();
                                file_body = file_body.child(
                                    div()
                                        .id("project-review-composer")
                                        .w_full()
                                        .mx(px(GestuSpacing::XL))
                                        .my(px(GestuSpacing::SM))
                                        .px(px(GestuSpacing::MD))
                                        .py(px(GestuSpacing::SM))
                                        .rounded(px(GestuRadius::CONTROL))
                                        .bg(argb_to_hsla(palette.surface_container))
                                        .border_1()
                                        .border_color(line)
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(GestuSpacing::SM))
                                        .child(div().flex_1().min_w_0().child(
                                            Input::new(input_ent).appearance(false).bordered(false),
                                        ))
                                        .child(
                                            div()
                                                .id("project-review-add-note")
                                                .cursor_pointer()
                                                .flex_shrink_0()
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(argb_to_hsla(palette.primary))
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_primary))
                                                .hover(|s| s.opacity(0.90))
                                                .on_click(move |_, window, app| {
                                                    on_review(
                                                        ReviewUiAction::AddNote {
                                                            task_id: tid.clone(),
                                                        },
                                                        window,
                                                        app,
                                                    )
                                                })
                                                .child(REVIEW_ADD_NOTE_LABEL),
                                        ),
                                );
                            }
                        }

                        // Saved notes anchored to this line.
                        if let Some(t) = &target_here {
                            for ann in &unresolved {
                                if ann.path.as_deref() == Some(t.path.as_str())
                                    && ann.line == Some(t.line)
                                    && ann.side.as_deref() == Some(t.side.as_str())
                                {
                                    file_body = file_body
                                        .child(annotation_card(palette, ann, editable, callbacks));
                                }
                            }
                        }
                    }
                }
                // Orphan notes for this file (anchor no longer in the
                // diff): still rendered so nothing silently vanishes.
                for ann in &unresolved {
                    let orphan = match (&ann.path, ann.line, &ann.side) {
                        (Some(p), Some(ln), Some(s)) => {
                            p == &file.path && !anchors.contains(&annotation_anchor_key(p, ln, s))
                        }
                        _ => false,
                    };
                    if orphan {
                        file_body =
                            file_body.child(annotation_card(palette, ann, editable, callbacks));
                    }
                }
                section = section.child(file_body);
                body = body.child(section);
            }
        }
    }
    root = root.child(body);

    // Bottom actions — AwaitingReview only (read-only otherwise).
    if editable {
        let has_notes = !unresolved.is_empty();
        let on_keep = callbacks.on_review_action.clone();
        let tid_keep = task.id.clone();
        let on_ask = callbacks.on_review_action.clone();
        let tid_ask = task.id.clone();
        let on_undo = callbacks.on_review_action.clone();
        let tid_undo = task.id.clone();

        let mut ask_btn = div()
            .id("project-review-ask")
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(GestuRadius::PILL))
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD);
        ask_btn = if has_notes {
            ask_btn
                .cursor_pointer()
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(line)
                .text_color(argb_to_hsla(palette.on_background))
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(move |_, window, app| {
                    on_ask(
                        ReviewUiAction::Ask {
                            task_id: tid_ask.clone(),
                        },
                        window,
                        app,
                    )
                })
        } else {
            ask_btn
                .bg(argb_to_hsla(sem.disabled_container))
                .text_color(argb_to_hsla(sem.disabled_content))
        };
        let ask_btn = ask_btn.child(REVIEW_ASK_LABEL);

        root = root.child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(GestuSpacing::XL))
                .py(px(GestuSpacing::MD))
                .border_t_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .id("project-review-keep")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .hover(|s| s.opacity(0.90))
                        .on_click(move |_, window, app| {
                            on_keep(
                                ReviewUiAction::Keep {
                                    task_id: tid_keep.clone(),
                                },
                                window,
                                app,
                            )
                        })
                        .child(REVIEW_KEEP_LABEL),
                )
                .child(ask_btn)
                .child(
                    div()
                        .id("project-review-undo")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.error))
                        .hover(|s| s.bg(argb_alpha(palette.error, 0.08)))
                        .on_click(move |_, window, app| {
                            on_undo(
                                ReviewUiAction::Undo {
                                    task_id: tid_undo.clone(),
                                },
                                window,
                                app,
                            )
                        })
                        .child(REVIEW_UNDO_LABEL),
                ),
        );
    }

    // S13: publish flow for kept (Done) jobs — Push, then Create PR.
    if task.status == WorkTaskStatus::Done {
        let mut bar = div()
            .w_full()
            .flex_shrink_0()
            .px(px(GestuSpacing::XL))
            .py(px(GestuSpacing::MD))
            .border_t_1()
            .border_color(line)
            .bg(argb_to_hsla(palette.surface_container_low))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(GestuSpacing::SM));

        if task.pushed_at.is_none() {
            let on_push = callbacks.on_review_action.clone();
            let tid_push = task.id.clone();
            bar = bar.child(
                div()
                    .id("project-review-push")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(14.0))
                    .py(px(7.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(palette.primary))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_primary))
                    .hover(|s| s.opacity(0.90))
                    .on_click(move |_, window, app| {
                        on_push(
                            ReviewUiAction::Push {
                                task_id: tid_push.clone(),
                            },
                            window,
                            app,
                        )
                    })
                    .child(REVIEW_PUSH_LABEL),
            );
        } else {
            bar = bar.child(
                div()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(palette.surface_container))
                    .border_1()
                    .border_color(line)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(REVIEW_PUSHED_LABEL),
            );
            if let Some(url) = &task.pr_url {
                bar = bar.child(
                    div()
                        .id("project-review-pr-link")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.primary))
                        .hover(|s| s.opacity(0.85))
                        .on_click({
                            let u = url.clone();
                            move |_, _, cx| {
                                cx.open_url(&u);
                            }
                        })
                        .child(REVIEW_PR_LABEL),
                );
            } else {
                let on_pr = callbacks.on_review_action.clone();
                let tid_pr = task.id.clone();
                bar = bar.child(
                    div()
                        .id("project-review-create-pr")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .on_click(move |_, window, app| {
                            on_pr(
                                ReviewUiAction::CreatePr {
                                    task_id: tid_pr.clone(),
                                },
                                window,
                                app,
                            )
                        })
                        .child(REVIEW_PR_LABEL),
                );
            }
        }
        root = root.child(bar);
    }

    root.into_any_element()
}

fn empty_projects(
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let on_new = callbacks.on_new_project.clone();
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .max_w(px(420.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(GestuSpacing::MD))
                .px(px(GestuSpacing::XL))
                .child(icon(
                    IconName::Folder,
                    px(36.0),
                    argb_to_hsla(palette.on_surface_variant),
                ))
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(20.0))
                        .text_center()
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(EMPTY_PROJECTS_TEXT),
                )
                .child(
                    div()
                        .id("project-pick-folder-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .hover(|s| s.opacity(0.90))
                        .on_click(move |_, _, app| on_new(app))
                        .child(icon(
                            IconName::FolderPlus,
                            px(14.0),
                            argb_to_hsla(palette.on_primary),
                        ))
                        .child("Pick a folder"),
                )
                .when_some(state.error.clone(), |el, err| {
                    el.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(err),
                    )
                }),
        )
        .into_any_element()
}

/// S5: tasks that open the Review view (in-place) instead of Chat.
pub fn opens_review(status: WorkTaskStatus) -> bool {
    matches!(
        status,
        WorkTaskStatus::AwaitingReview | WorkTaskStatus::ChangesRequested | WorkTaskStatus::Done
    )
}

fn task_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    task: &WorkTask,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let sem = GestuSemantics::for_palette(palette);
    let (chip_bg, chip_fg) = match status_tone(task.status) {
        StatusTone::Muted => (palette.surface_container_high, palette.on_surface_variant),
        StatusTone::Info => (sem.status_info_container, sem.on_status_info_container),
        StatusTone::Warn => (sem.status_warn_container, sem.on_status_warn_container),
        StatusTone::Ok => (sem.status_ok_container, sem.on_status_ok_container),
        StatusTone::Error => (palette.error_container, palette.on_error_container),
    };
    // S6a: glyph prefixes the status label, colored by its own tone.
    let (glyph, glyph_tone) = status_glyph(task.status);
    let glyph_fg = match glyph_tone {
        StatusTone::Muted => palette.on_surface_variant,
        StatusTone::Info => sem.status_info,
        StatusTone::Warn => sem.status_warn,
        StatusTone::Ok => sem.status_ok,
        StatusTone::Error => palette.error,
    };
    let date = short_date(task.created_at);
    let conversation_id = task.conversation_id.clone();

    let mut card = div()
        .id(SharedString::from(format!("project-task-{}", task.id)))
        .w_full()
        .min_w_0()
        .p(px(GestuSpacing::MD))
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(hairline(palette))
        .bg(argb_to_hsla(palette.surface_container_low))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::SM));

    if opens_review(task.status) {
        // S5: AwaitingReview / ChangesRequested / Done open the Review
        // view in-place; every other status keeps the Chat behavior.
        let on_review = callbacks.on_review_action.clone();
        let tid = task.id.clone();
        card = card
            .cursor_pointer()
            .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
            .on_click(move |_, window, app| {
                on_review(ReviewUiAction::Open(tid.clone()), window, app)
            });
    } else if let Some(cid) = conversation_id {
        let ctrl_open = ctrl.clone();
        card = card
            .cursor_pointer()
            .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
            .on_click(move |_, _, app| {
                // `select_conversation` loads the conversation and switches
                // the active route to Chat (state.rs).
                ctrl_open.select_conversation(&cid);
                app.refresh_windows();
            });
    }

    // S25: "Stop job" cancel for Running dispatches (immediate, no
    // consent gate — mirrors Chat stop). Styled like the Undo danger
    // text button; stops propagation so the card's open-chat click
    // doesn't also fire.
    let on_stop_job = callbacks.on_review_action.clone();
    let tid_stop_job = task.id.clone();
    let on_discard_job = callbacks.on_review_action.clone();
    let tid_discard_job = task.id.clone();

    // Two-row card: the title wraps full-width on its own row (real job titles
    // are long; single-line truncation made near-identical test jobs
    // indistinguishable), with date/status/actions subordinated to a meta row.
    let show_discard = matches!(
        task.status,
        WorkTaskStatus::AwaitingReview | WorkTaskStatus::Failed | WorkTaskStatus::ChangesRequested
    );
    let mut meta = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::SM))
        .when(!date.is_empty(), |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .font_family("JetBrains Mono")
                    .text_size(px(GestuTypeScale::CAPTION))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(date),
            )
        })
        .child(
            div()
                .id(SharedString::from(format!(
                    "project-task-status-{}",
                    task.id
                )))
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(GestuRadius::PILL))
                .bg(argb_to_hsla(chip_bg))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_size(px(GestuTypeScale::SMALL))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(chip_fg))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(GestuTypeScale::SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(glyph_fg))
                        .child(glyph),
                )
                .child(AppController::dispatch_status_label(&task.status)),
        )
        .child(div().flex_1());
    meta = meta.when(task.status == WorkTaskStatus::Running, move |el| {
        el.child(
            div()
                .id(SharedString::from(format!(
                    "project-task-stop-{}",
                    tid_stop_job.clone()
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(GestuRadius::PILL))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.error))
                .hover(|s| s.bg(argb_alpha(palette.error, 0.08)))
                .on_click(move |_, window, app| {
                    app.stop_propagation();
                    on_stop_job(
                        ReviewUiAction::CancelDispatch {
                            task_id: tid_stop_job.clone(),
                        },
                        window,
                        app,
                    )
                })
                .child(STOP_JOB_LABEL),
        )
    });
    meta = meta.when(show_discard, move |el| {
        el.child(
            div()
                .id(SharedString::from(format!(
                    "project-task-discard-{}",
                    tid_discard_job.clone()
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(GestuRadius::PILL))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.error))
                .hover(|s| s.bg(argb_alpha(palette.error, 0.08)))
                .on_click(move |_, window, app| {
                    app.stop_propagation();
                    on_discard_job(
                        ReviewUiAction::Undo {
                            task_id: tid_discard_job.clone(),
                        },
                        window,
                        app,
                    )
                })
                .child(DISCARD_JOB_LABEL),
        )
    });

    card.child(
        div()
            .w_full()
            .min_w_0()
            .text_size(px(GestuTypeScale::BODY))
            .font_weight(FontWeight::MEDIUM)
            .text_color(argb_to_hsla(palette.on_background))
            .child(task.title.clone()),
    )
    .child(meta)
    .into_any_element()
}

/// S7b: one radio chip in the scheduled form (kind / weekday rows).
fn form_chip(
    palette: &GestuPalette,
    id: String,
    label: &'static str,
    selected: bool,
    on_click: Arc<dyn Fn(&mut App) + 'static>,
) -> AnyElement {
    let line = hairline(palette);
    let mut chip = div()
        .id(SharedString::from(id))
        .cursor_pointer()
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .flex_row()
        .items_center()
        .text_size(px(GestuTypeScale::SMALL))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .on_click(move |_, _, app| on_click(app))
        .child(label);
    chip = if selected {
        chip.bg(argb_to_hsla(palette.primary))
            .text_color(argb_to_hsla(palette.on_primary))
    } else {
        chip.bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(line)
            .text_color(argb_to_hsla(palette.on_surface_variant))
            .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
    };
    chip.into_any_element()
}

fn schedule_kind_slug(kind: ScheduleKind) -> &'static str {
    match kind {
        ScheduleKind::EveryDay => "every-day",
        ScheduleKind::Weekdays => "weekdays",
        ScheduleKind::Weekly => "weekly",
    }
}

/// S7b: Scheduled section under the task list (selected project):
/// header, one row per project-bound scheduled task, then the always
/// rendered (non-collapsible) add form. Delete is immediate — no
/// confirm, no undo in v1: losing a schedule costs nothing but the
/// schedule itself (see `ProjectsCallbacks::on_delete_scheduled`).
fn scheduled_section(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
    project_id: &str,
) -> AnyElement {
    let line = hairline(palette);
    let scheduled: Vec<ScheduledTask> = ctrl
        .task_store
        .list_tasks()
        .into_iter()
        .filter(|t| is_scheduled_for_project(t, project_id))
        .collect();

    let mut section = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::SM))
        .child(
            div()
                .text_size(px(GestuTypeScale::TITLE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(SCHEDULED_SECTION_HEADER),
        );

    if scheduled.is_empty() {
        section = section.child(
            div()
                .text_size(px(GestuTypeScale::SMALL))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(SCHEDULED_EMPTY_TEXT),
        );
    }
    for task in &scheduled {
        let on_delete = callbacks.on_delete_scheduled.clone();
        let on_edit = callbacks.on_edit_scheduled.clone();
        let tid = task.id.clone();
        let tid_edit = task.id.clone();
        let mut row = div()
            .id(SharedString::from(format!(
                "project-scheduled-row-{}",
                task.id
            )))
            .w_full()
            .min_w_0()
            .px(px(GestuSpacing::MD))
            .py(px(GestuSpacing::SM))
            .rounded(px(GestuRadius::CARD))
            .border_1()
            .border_color(line)
            .bg(argb_to_hsla(palette.surface_container_low))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(GestuSpacing::SM))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(GestuTypeScale::SMALL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(schedule_label(task)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(GestuTypeScale::SMALL))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(task.prompt.clone()),
            );
        if let Some(preset) = task.safety_preset.as_deref().and_then(preset_label_for_id) {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(palette.secondary_container))
                    .text_size(px(GestuTypeScale::SMALL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_secondary_container))
                    .child(preset),
            );
        }
        row = row.child(
            div()
                .id(SharedString::from(format!(
                    "project-scheduled-edit-{}",
                    task.id
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(GestuRadius::PILL))
                .text_size(px(GestuTypeScale::SMALL))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(move |_, window, app| on_edit(tid_edit.clone(), window, app))
                .child(EDIT_LABEL),
        );
        row = row.child(
            div()
                .id(SharedString::from(format!(
                    "project-scheduled-delete-{}",
                    task.id
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .w(px(24.0))
                .h(px(24.0))
                .rounded(px(GestuRadius::SMALL))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(move |_, _, app| on_delete(tid.clone(), app))
                .child(icon(
                    IconName::Trash,
                    px(12.0),
                    argb_to_hsla(palette.on_surface_variant),
                )),
        );
        section = section.child(row);
    }

    section
        .child(scheduled_form(palette, state, callbacks))
        .into_any_element()
}

/// S7b: compact add form card (prompt, Runs chips, weekday chips when
/// Weekly, time, preset chips + summary, inline error, Schedule).
fn scheduled_form(
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let line = hairline(palette);

    let mut kind_chips = div().flex().flex_row().gap(px(GestuSpacing::SM));
    for kind in ScheduleKind::ALL.iter().copied() {
        let on_kind = callbacks.on_scheduled_kind_change.clone();
        kind_chips = kind_chips.child(form_chip(
            palette,
            format!("project-scheduled-kind-{}", schedule_kind_slug(kind)),
            schedule_kind_label(kind),
            kind == state.scheduled_kind,
            Arc::new(move |app| on_kind(kind, app)),
        ));
    }
    let runs_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::SM))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(SCHEDULE_RUNS_LABEL),
        )
        .child(kind_chips);

    let mut form = div()
        .w_full()
        .min_w_0()
        .p(px(GestuSpacing::MD))
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::SM))
        .child(
            div()
                .w_full()
                .rounded(px(GestuRadius::CONTROL))
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(line)
                .px(px(10.0))
                .py(px(6.0))
                .child(
                    Textarea::new(&state.scheduled_prompt)
                        .appearance(false)
                        .bordered(false),
                ),
        )
        .child(runs_row);

    if state.scheduled_kind == ScheduleKind::Weekly {
        let mut weekday_chips = div().flex().flex_row().gap(px(5.0));
        for (dow, label) in SCHEDULE_WEEKDAYS {
            let on_weekday = callbacks.on_scheduled_weekday_change.clone();
            weekday_chips = weekday_chips.child(form_chip(
                palette,
                format!("project-scheduled-weekday-{dow}"),
                label,
                dow == state.scheduled_weekday,
                Arc::new(move |app| on_weekday(dow, app)),
            ));
        }
        form = form.child(weekday_chips);
    }

    let on_create = callbacks.on_create_scheduled.clone();
    form = form
        .child(
            div()
                .w(px(110.0))
                .rounded(px(GestuRadius::SMALL))
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(line)
                .px(px(10.0))
                .py(px(6.0))
                .child(
                    Input::new(&state.scheduled_time)
                        .appearance(false)
                        .bordered(false),
                ),
        )
        .child(preset_chips(
            palette,
            state.scheduled_preset,
            "project-scheduled-preset-",
            callbacks.on_scheduled_preset_change.clone(),
        ))
        .child(
            div()
                .min_w_0()
                .text_size(px(GestuTypeScale::SMALL))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(state.scheduled_preset.layman_summary()),
        );

    let mut bottom = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::SM));
    if let Some(err) = &state.scheduled_error {
        bottom = bottom.child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(GestuTypeScale::SMALL))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(err.clone()),
        );
    } else {
        bottom = bottom.child(div().flex_1());
    }
    // S31: while editing, the submit saves in place and a Cancel
    // edit affordance appears beside it; otherwise this is the
    // create form exactly as before.
    let editing = state.editing_scheduled_id.is_some();
    if editing {
        let on_cancel_edit = callbacks.on_cancel_scheduled_edit.clone();
        bottom = bottom.child(
            div()
                .id("project-scheduled-cancel-edit")
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(GestuRadius::PILL))
                .border_1()
                .border_color(line)
                .text_size(px(GestuTypeScale::SMALL))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .on_click(move |_, window, app| on_cancel_edit(window, app))
                .child(CANCEL_EDIT_LABEL),
        );
    }
    bottom = bottom.child(
        div()
            .id("project-scheduled-submit")
            .cursor_pointer()
            .flex_shrink_0()
            .px(px(14.0))
            .py(px(7.0))
            .rounded(px(GestuRadius::PILL))
            .bg(argb_to_hsla(palette.primary))
            .text_size(px(GestuTypeScale::SMALL))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(argb_to_hsla(palette.on_primary))
            .hover(|s| s.opacity(0.90))
            .on_click(move |_, window, app| on_create(window, app))
            .child(if editing {
                SAVE_CHANGES_LABEL
            } else {
                SCHEDULE_SUBMIT_LABEL
            }),
    );
    form.child(bottom).into_any_element()
}

/// S7b: preset chip row shared by the new-job and scheduled forms
/// (same rendering; each form keeps its own selected preset + callback).
fn preset_chips(
    palette: &GestuPalette,
    selected: SafetyPreset,
    id_prefix: &str,
    on_change: Arc<dyn Fn(SafetyPreset, &mut App) + 'static>,
) -> AnyElement {
    let line = hairline(palette);
    let mut chips = div().flex().flex_row().gap(px(GestuSpacing::SM));
    for preset in SafetyPreset::ALL.iter().copied() {
        let is_selected = preset == selected;
        let on_preset = on_change.clone();
        let mut chip = div()
            .id(SharedString::from(format!("{id_prefix}{}", preset.id())))
            .cursor_pointer()
            .px(px(12.0))
            .py(px(5.0))
            .rounded(px(GestuRadius::PILL))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .text_size(px(GestuTypeScale::SMALL))
            .font_weight(if is_selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .on_click(move |_, _, app| on_preset(preset, app))
            .child(preset_label(preset));
        chip = if is_selected {
            chip.bg(argb_to_hsla(palette.primary))
                .text_color(argb_to_hsla(palette.on_primary))
        } else {
            chip.bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(line)
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
        };
        chips = chips.child(chip);
    }
    chips.into_any_element()
}

fn new_job_form(
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let line = hairline(palette);
    let on_start = callbacks.on_start_job.clone();

    let chips = preset_chips(
        palette,
        state.preset,
        "project-preset-",
        callbacks.on_preset_change.clone(),
    );

    div()
        .w_full()
        .flex_shrink_0()
        .px(px(GestuSpacing::XL))
        .py(px(GestuSpacing::MD))
        .border_t_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::SM))
        .child(
            div()
                .w_full()
                .rounded(px(GestuRadius::CONTROL))
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(line)
                .px(px(10.0))
                .py(px(6.0))
                .child(
                    Textarea::new(&state.prompt)
                        .appearance(false)
                        .bordered(false),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(GestuSpacing::MD))
                .child(chips)
                .child(
                    div()
                        .id("project-start-job-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(GestuTypeScale::SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .hover(|s| s.opacity(0.90))
                        .on_click(move |_, window, app| on_start(window, app))
                        .child(icon(
                            IconName::Play,
                            px(13.0),
                            argb_to_hsla(palette.on_primary),
                        ))
                        .child("Start job"),
                ),
        )
        .child(
            div()
                .min_w_0()
                .text_size(px(GestuTypeScale::SMALL))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(state.preset.layman_summary()),
        )
        .when_some(state.form_error.clone(), |el, err| {
            el.child(
                div()
                    .text_size(px(GestuTypeScale::SMALL))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(err),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str) -> Project {
        Project {
            id: id.to_string(),
            name: id.to_string(),
            root_path: format!(r"C:\{id}"),
            remote_url: None,
            default_branch: None,
            created_at: 0,
            updated_at: 0,
            archived: false,
        }
    }

    fn task(id: &str, status: WorkTaskStatus, updated_at: i64) -> WorkTask {
        WorkTask {
            id: id.to_string(),
            project_id: "p1".to_string(),
            worktree_id: None,
            title: id.to_string(),
            prompt: String::new(),
            status,
            conversation_id: None,
            safety_preset: None,
            model_instance_id: None,
            model_id: None,
            thinking_depth: None,
            base_sha: None,
            pr_url: None,
            pr_number: None,
            pushed_at: None,
            created_at: updated_at,
            updated_at,
        }
    }

    #[test]
    fn empty_state_strings_are_exact() {
        assert_eq!(
            EMPTY_PROJECTS_TEXT,
            "Projects are folders Gestu works in. Pick a folder to start \u{2014} Gestu makes a safe copy for each job, so your original only changes when you choose Keep."
        );
        assert_eq!(
            EMPTY_TASKS_TEXT,
            "No jobs yet \u{2014} use New job to describe one."
        );
        assert_eq!(CLEAR_FINISHED_LABEL, "Clear finished");
        assert_eq!(NO_CURRENT_JOBS_TEXT, "No current jobs.");
        assert_eq!(PROMPT_PLACEHOLDER, "What would you like done?");
    }

    #[test]
    fn browser_strings_are_exact() {
        assert_eq!(BROWSER_TOGGLE_LABEL, "Browser");
        assert_eq!(BROWSER_ADDRESS_PLACEHOLDER, "Type a web address");
        assert_eq!(DESIGN_MODE_OFF_LABEL, "Select element");
        assert_eq!(DESIGN_MODE_ON_LABEL, "Selecting\u{2026}");
        assert_eq!(BROWSER_POP_OUT_LABEL, "Pop out");
        assert_eq!(BROWSER_DOCK_LABEL, "Dock");
        assert_eq!(BROWSER_HINT_ID, "tip.browser_first");
        assert_eq!(
            BROWSER_HINT_TEXT,
            "This is a mini web browser inside Gestu. Pages stay here. Press Esc in the page to come back to Gestu."
        );
    }

    #[test]
    fn pop_toggle_label_and_icon_follow_popped_state() {
        assert_eq!(browser_pop_toggle_label(false), "Pop out");
        assert_eq!(browser_pop_toggle_label(true), "Dock");
        assert_eq!(browser_pop_toggle_icon(false), IconName::Maximize2);
        assert_eq!(browser_pop_toggle_icon(true), IconName::Minimize2);
    }

    #[test]
    fn preset_chips_follow_all_order_with_exact_labels_and_ids() {
        let chips: Vec<(&str, &str)> = SafetyPreset::ALL
            .iter()
            .map(|p| (p.id(), preset_label(*p)))
            .collect();
        assert_eq!(
            chips,
            vec![
                ("safe", "Safe"),
                ("standard", "Standard"),
                ("full_access", "Full access"),
            ]
        );
        // Defaults: Standard preset, nothing selected, no errors.
        assert_eq!(SafetyPreset::default(), SafetyPreset::Safe);
    }

    #[test]
    fn needs_you_chip_text_is_bullet_count_label() {
        assert_eq!(needs_you_chip_text(1), "\u{25cf} 1 need your answer");
        assert_eq!(needs_you_chip_text(12), "\u{25cf} 12 need your answer");
    }

    #[test]
    fn effective_selection_falls_back_to_first_project() {
        let projects = vec![project("a"), project("b")];
        assert_eq!(
            effective_selected_id(&projects, Some("b")).as_deref(),
            Some("b")
        );
        assert_eq!(
            effective_selected_id(&projects, Some("gone")).as_deref(),
            Some("a")
        );
        assert_eq!(effective_selected_id(&projects, None).as_deref(), Some("a"));
        assert_eq!(effective_selected_id(&[], Some("a")), None);
        assert_eq!(effective_selected_id(&[], None), None);
    }

    #[test]
    fn status_tones_cover_every_status() {
        assert_eq!(status_tone(WorkTaskStatus::Queued), StatusTone::Muted);
        assert_eq!(status_tone(WorkTaskStatus::Running), StatusTone::Info);
        assert_eq!(
            status_tone(WorkTaskStatus::AwaitingReview),
            StatusTone::Warn
        );
        assert_eq!(
            status_tone(WorkTaskStatus::ChangesRequested),
            StatusTone::Warn
        );
        assert_eq!(status_tone(WorkTaskStatus::Done), StatusTone::Ok);
        assert_eq!(status_tone(WorkTaskStatus::Failed), StatusTone::Error);
        assert_eq!(status_tone(WorkTaskStatus::Cancelled), StatusTone::Muted);
    }

    #[test]
    fn status_glyphs_cover_every_status() {
        assert_eq!(
            status_glyph(WorkTaskStatus::Queued),
            ("\u{25cf}", StatusTone::Muted)
        );
        assert_eq!(
            status_glyph(WorkTaskStatus::Running),
            ("\u{25cf}", StatusTone::Info)
        );
        assert_eq!(
            status_glyph(WorkTaskStatus::AwaitingReview),
            ("?", StatusTone::Warn)
        );
        assert_eq!(
            status_glyph(WorkTaskStatus::ChangesRequested),
            ("?", StatusTone::Warn)
        );
        assert_eq!(
            status_glyph(WorkTaskStatus::Done),
            ("\u{2713}", StatusTone::Ok)
        );
        assert_eq!(
            status_glyph(WorkTaskStatus::Failed),
            ("!", StatusTone::Error)
        );
        assert_eq!(
            status_glyph(WorkTaskStatus::Cancelled),
            ("\u{00d7}", StatusTone::Muted)
        );
    }

    #[test]
    fn finished_filter_hides_only_done_and_cancelled() {
        for status in [
            WorkTaskStatus::Queued,
            WorkTaskStatus::Running,
            WorkTaskStatus::AwaitingReview,
            WorkTaskStatus::ChangesRequested,
            WorkTaskStatus::Failed,
        ] {
            assert!(!is_finished(status), "{status:?} is not finished");
        }
        for status in [WorkTaskStatus::Done, WorkTaskStatus::Cancelled] {
            assert!(is_finished(status), "{status:?} is finished");
        }
        // Segment filter: each status lands in exactly one non-All segment,
        // and All shows everything.
        use WorkTaskStatus as S;
        let cases: [(S, ProjectsFilter); 7] = [
            (S::AwaitingReview, ProjectsFilter::NeedsReview),
            (S::ChangesRequested, ProjectsFilter::NeedsReview),
            (S::Running, ProjectsFilter::Working),
            (S::Queued, ProjectsFilter::Working),
            (S::Failed, ProjectsFilter::Failed),
            (S::Done, ProjectsFilter::Finished),
            (S::Cancelled, ProjectsFilter::Finished),
        ];
        for (status, home) in cases {
            for f in ProjectsFilter::ALL {
                assert_eq!(
                    task_visible(status, f),
                    f == ProjectsFilter::All || f == home,
                    "{status:?} in {f:?}"
                );
            }
        }
    }

    #[test]
    fn task_groups_partition_in_display_order() {
        let mk = |status: WorkTaskStatus, created_at: i64| WorkTask {
            id: format!("t-{created_at}"),
            project_id: "p1".into(),
            worktree_id: None,
            title: format!("job {created_at}"),
            prompt: String::new(),
            status,
            conversation_id: None,
            safety_preset: Some("safe".to_string()),
            model_instance_id: None,
            model_id: None,
            thinking_depth: None,
            base_sha: None,
            pr_url: None,
            pr_number: None,
            pushed_at: None,
            created_at,
            updated_at: created_at,
        };
        let tasks = vec![
            mk(WorkTaskStatus::Done, 1),
            mk(WorkTaskStatus::AwaitingReview, 2),
            mk(WorkTaskStatus::Running, 3),
            mk(WorkTaskStatus::Failed, 4),
        ];
        let refs: Vec<&WorkTask> = tasks.iter().collect();
        let groups = project_task_groups(&refs);
        let labels: Vec<&str> = groups.iter().map(|(l, _)| *l).collect();
        assert_eq!(labels, ["Needs review", "Working", "Failed", "Finished"]);
        assert!(groups.iter().all(|(_, g)| g.len() == 1));
    }

    #[test]
    fn sort_tasks_is_user_first_then_newest() {
        let mut tasks = vec![
            task("done-new", WorkTaskStatus::Done, 900),
            task("running-old", WorkTaskStatus::Running, 100),
            task("review", WorkTaskStatus::AwaitingReview, 50),
            task("running-new", WorkTaskStatus::Running, 800),
            task("queued", WorkTaskStatus::Queued, 950),
        ];
        sort_tasks(&mut tasks);
        let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["review", "running-new", "running-old", "queued", "done-new"]
        );
    }

    #[test]
    fn title_from_prompt_uses_first_line_capped() {
        assert_eq!(title_from_prompt("Fix the bug\nmore detail"), "Fix the bug");
        assert_eq!(
            title_from_prompt("\n  tidy   the  readme \n"),
            "tidy the readme"
        );
        assert_eq!(title_from_prompt(""), "");
        let long = title_from_prompt(&"x".repeat(200));
        assert_eq!(long.chars().count(), 81);
        assert!(long.ends_with('\u{2026}'));
    }

    #[test]
    fn review_strings_are_exact_and_opens_review_gate() {
        assert_eq!(REVIEW_BACK_LABEL, "\u{2190} Back to jobs");
        assert_eq!(OPEN_IN_HARNESS_LABEL, "Open in Harness");
        assert_eq!(REVIEW_KEEP_LABEL, "Keep changes");
        assert_eq!(REVIEW_ASK_LABEL, "Ask for changes");
        assert_eq!(REVIEW_UNDO_LABEL, "Undo\u{2026}");
        assert_eq!(REVIEW_PUSH_LABEL, "Push");
        assert_eq!(REVIEW_PR_LABEL, "Create PR");
        assert_eq!(REVIEW_PUSHED_LABEL, "Pushed");
        assert_eq!(REVIEW_NEW_LABEL, "New");
        assert_eq!(REVIEW_BINARY_LABEL, "Binary file");
        assert_eq!(REVIEW_ADD_NOTE_LABEL, "Add note");
        assert_eq!(STOP_JOB_LABEL, "Stop job");
        assert_eq!(DISCARD_JOB_LABEL, "Discard");
        assert_eq!(REVIEW_NOTE_PLACEHOLDER, "What should change here?");
        assert!(opens_review(WorkTaskStatus::AwaitingReview));
        assert!(opens_review(WorkTaskStatus::ChangesRequested));
        assert!(opens_review(WorkTaskStatus::Done));
        assert!(!opens_review(WorkTaskStatus::Queued));
        assert!(!opens_review(WorkTaskStatus::Running));
        assert!(!opens_review(WorkTaskStatus::Failed));
        assert!(!opens_review(WorkTaskStatus::Cancelled));
    }

    #[test]
    fn review_summary_line_formats_counts_duration_preset() {
        let diff = parse_unified_diff(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
        );
        let mut task = task("t1", WorkTaskStatus::AwaitingReview, 0);
        task.created_at = 0;
        task.updated_at = 90_000;
        task.safety_preset = Some("standard".into());
        assert_eq!(
            review_summary_line(&diff.files, &task),
            "1 file changed · +1 -1 · 1m 30s · Standard"
        );
        task.safety_preset = None;
        task.updated_at = 0;
        assert_eq!(
            review_summary_line(&diff.files, &task),
            "1 file changed · +1 -1"
        );
        assert_eq!(review_summary_line(&[], &task), "0 files changed");
    }

    #[test]
    fn parse_unified_diff_multi_file_structure_and_counts() {
        let text = r"diff --git a/src/main.rs b/src/main.rs
index 111..222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,3 @@ fn header
 line1
-line2
+line2 changed
 line3
\ No newline at end of file
diff --git a/added.txt b/added.txt
new file mode 100644
index 000..333
--- /dev/null
+++ b/added.txt
@@ -0,0 +1,2 @@
+hello
+world
diff --git a/bin.dat b/bin.dat
index 444..555 100644
Binary files a/bin.dat and b/bin.dat differ
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 666..000
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";
        let diff = parse_unified_diff(text);
        assert_eq!(diff.files.len(), 4, "{diff:?}");

        let main = &diff.files[0];
        assert_eq!(main.path, "src/main.rs");
        assert_eq!(main.old_path.as_deref(), Some("src/main.rs"));
        assert!(!main.is_new && !main.is_binary);
        assert_eq!((main.additions, main.deletions), (1, 1));
        assert_eq!(main.hunks.len(), 1);
        let hunk = &main.hunks[0];
        assert_eq!(
            (
                hunk.old_start,
                hunk.old_lines,
                hunk.new_start,
                hunk.new_lines
            ),
            (1, 3, 1, 3)
        );
        assert!(hunk.header.starts_with("@@ -1,3 +1,3 @@"));
        let kinds: Vec<(ReviewLineKind, Option<u32>, Option<u32>)> = hunk
            .lines
            .iter()
            .map(|l| (l.kind, l.old_lineno, l.new_lineno))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (ReviewLineKind::Context, Some(1), Some(1)),
                (ReviewLineKind::Removed, Some(2), None),
                (ReviewLineKind::Added, None, Some(2)),
                (ReviewLineKind::Context, Some(3), Some(3)),
            ]
        );
        assert_eq!(hunk.lines[2].content, "line2 changed");

        let added = &diff.files[1];
        assert_eq!(added.path, "added.txt");
        assert!(added.is_new);
        assert_eq!(added.old_path, None);
        assert_eq!((added.additions, added.deletions), (2, 0));
        assert_eq!(added.hunks[0].lines[1].new_lineno, Some(2));

        let bin = &diff.files[2];
        assert_eq!(bin.path, "bin.dat");
        assert!(bin.is_binary);
        assert!(bin.hunks.is_empty());

        let gone = &diff.files[3];
        assert_eq!(gone.path, "gone.txt", "deleted file keeps old path");
        assert_eq!((gone.additions, gone.deletions), (0, 1));

        // Empty diff and truncation-only input parse to no files.
        assert!(parse_unified_diff("").files.is_empty());
        assert!(
            parse_unified_diff("[... truncated: diff exceeded 512 KiB ...]\n")
                .files
                .is_empty()
        );
    }

    #[test]
    fn build_untracked_file_is_added_view_bounded_and_binary_aware() {
        let f = build_untracked_file("new.txt", b"one\ntwo\nthree");
        assert!(f.is_new && !f.is_binary);
        assert_eq!((f.additions, f.deletions), (3, 0));
        assert_eq!(f.hunks.len(), 1);
        assert_eq!(f.hunks[0].lines[2].content, "three");
        assert_eq!(f.hunks[0].lines[2].new_lineno, Some(3));
        assert!(
            f.hunks[0]
                .lines
                .iter()
                .all(|l| l.kind == ReviewLineKind::Added)
        );

        // Bounded: a >512 KiB single line is capped at the byte limit.
        let big = vec![b'x'; MAX_UNTRACKED_BYTES + 4096];
        let f = build_untracked_file("big.txt", &big);
        assert_eq!(f.hunks[0].lines[0].content.len(), MAX_UNTRACKED_BYTES);

        // NUL byte in the sniff window -> binary, no line view.
        let f = build_untracked_file("raw.bin", b"a\0b\n");
        assert!(f.is_binary);
        assert!(f.hunks.is_empty());
    }

    fn scheduled(cron: Option<&str>, project_id: Option<&str>) -> ScheduledTask {
        use gestu_storage::models::{TaskStatus, TaskTrigger};
        ScheduledTask {
            id: "s1".to_string(),
            description: "Nightly".to_string(),
            prompt: "tidy".to_string(),
            scheduled_at_epoch_ms: 0,
            created_at_epoch_ms: 0,
            cron: cron.map(str::to_string),
            trigger: TaskTrigger::Cron,
            status: TaskStatus::Pending,
            last_result: None,
            consecutive_failures: 0,
            reviewed_retry: false,
            running_since_epoch_ms: 0,
            recent_executions: Vec::new(),
            is_hidden: false,
            project_id: project_id.map(str::to_string),
            safety_preset: None,
        }
    }

    #[test]
    fn scheduled_strings_are_exact() {
        assert_eq!(SCHEDULED_SECTION_HEADER, "Scheduled");
        assert_eq!(SCHEDULED_EMPTY_TEXT, "Nothing scheduled yet.");
        assert_eq!(SCHEDULE_RUNS_LABEL, "Runs");
        assert_eq!(schedule_kind_label(ScheduleKind::EveryDay), "Every day");
        assert_eq!(schedule_kind_label(ScheduleKind::Weekdays), "Weekdays");
        assert_eq!(schedule_kind_label(ScheduleKind::Weekly), "Weekly");
        let weekdays: Vec<&str> = SCHEDULE_WEEKDAYS.iter().map(|(_, l)| *l).collect();
        assert_eq!(
            weekdays,
            vec!["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        );
        assert_eq!(SCHEDULE_TIME_PLACEHOLDER, "09:00");
        assert_eq!(SCHEDULED_PROMPT_PLACEHOLDER, "What should happen?");
        assert_eq!(SCHEDULE_SUBMIT_LABEL, "Schedule");
        assert_eq!(EDIT_LABEL, "Edit");
        assert_eq!(SAVE_CHANGES_LABEL, "Save changes");
        assert_eq!(CANCEL_EDIT_LABEL, "Cancel edit");
        assert_eq!(SCHEDULE_TIME_ERROR, "Use 24-hour time like 09:30.");
        assert_eq!(SCHEDULE_PROMPT_ERROR, "Tell Gestu what should happen.");
    }

    #[test]
    fn schedule_label_table() {
        let label = |cron: Option<&str>| schedule_label(&scheduled(cron, Some("p1")));
        assert_eq!(label(Some("0 9 * * *")), "Every day 09:00");
        assert_eq!(label(Some("30 9 * * 1-5")), "Weekdays 09:30");
        assert_eq!(label(Some("5 9 * * 1")), "Weekly Mon 09:05");
        assert_eq!(label(Some("0 0 * * *")), "Every day 00:00");
        assert_eq!(label(Some("15 23 * * 6")), "Weekly Sat 23:15");
        assert_eq!(label(Some("15 23 * * 0")), "Weekly Sun 23:15");
        assert_eq!(label(Some("15 23 * * 7")), "Weekly Sun 23:15");
        // Fallbacks: non-preset forms keep the stored expression.
        assert_eq!(label(Some("*/15 9 * * 1")), "Cron */15 9 * * 1");
        assert_eq!(label(Some("0 9 1 * *")), "Cron 0 9 1 * *");
        assert_eq!(label(Some("0 9 * * 1,3")), "Cron 0 9 * * 1,3");
        assert_eq!(label(Some("0 9 * *")), "Cron 0 9 * *");
        assert_eq!(label(Some("60 9 * * *")), "Cron 60 9 * * *");
        assert_eq!(label(Some("0 24 * * *")), "Cron 0 24 * * *");
        assert_eq!(label(Some("garbage")), "Cron garbage");
        assert_eq!(label(None), "Cron");
    }

    #[test]
    fn schedule_builder_round_trips_through_label() {
        let cases = [
            (
                ScheduleKind::EveryDay,
                None,
                "09:00",
                "0 9 * * *",
                "Every day 09:00",
            ),
            (
                ScheduleKind::Weekdays,
                None,
                "09:30",
                "30 9 * * 1-5",
                "Weekdays 09:30",
            ),
            (
                ScheduleKind::Weekly,
                Some(1),
                "09:05",
                "5 9 * * 1",
                "Weekly Mon 09:05",
            ),
            (
                ScheduleKind::Weekly,
                Some(0),
                "00:00",
                "0 0 * * 0",
                "Weekly Sun 00:00",
            ),
            (
                ScheduleKind::Weekly,
                Some(6),
                "23:15",
                "15 23 * * 6",
                "Weekly Sat 23:15",
            ),
        ];
        for (kind, weekday, time, cron, label) in cases {
            let built = schedule_chip_to_cron(kind, weekday, time).expect("valid form");
            assert_eq!(built, cron, "{kind:?}");
            assert_eq!(schedule_label(&scheduled(Some(&built), Some("p1"))), label);
        }
    }

    #[test]
    fn schedule_builder_validation_errors_are_exact() {
        for bad in [
            "9:00", "24:00", "09:60", "09:0", "0900", "ab:cd", "09:30:00", "", "  ",
        ] {
            assert_eq!(
                schedule_chip_to_cron(ScheduleKind::EveryDay, None, bad),
                Err(SCHEDULE_TIME_ERROR.to_string()),
                "time {bad:?}"
            );
        }
        // Surrounding whitespace is trimmed before the strict check.
        assert_eq!(
            schedule_chip_to_cron(ScheduleKind::EveryDay, None, " 09:30 ").as_deref(),
            Ok("30 9 * * *")
        );
        // Weekday required iff Weekly.
        assert!(schedule_chip_to_cron(ScheduleKind::Weekly, None, "09:00").is_err());
        assert!(schedule_chip_to_cron(ScheduleKind::Weekly, Some(7), "09:00").is_err());
        assert!(schedule_chip_to_cron(ScheduleKind::EveryDay, Some(1), "09:00").is_err());
        assert!(schedule_chip_to_cron(ScheduleKind::Weekdays, Some(1), "09:00").is_err());
    }

    #[test]
    fn scheduled_form_cron_validates_prompt_then_time() {
        assert_eq!(
            scheduled_form_cron("  ", "09:00", ScheduleKind::EveryDay, None),
            Err(SCHEDULE_PROMPT_ERROR.to_string())
        );
        // Prompt error wins over a bad time (untouched form).
        assert_eq!(
            scheduled_form_cron("", "bogus", ScheduleKind::EveryDay, None),
            Err(SCHEDULE_PROMPT_ERROR.to_string())
        );
        assert_eq!(
            scheduled_form_cron("tidy", "bogus", ScheduleKind::EveryDay, None),
            Err(SCHEDULE_TIME_ERROR.to_string())
        );
        assert_eq!(
            scheduled_form_cron("  tidy  ", "09:30", ScheduleKind::Weekdays, None),
            Ok(("tidy".to_string(), "30 9 * * 1-5".to_string()))
        );
    }

    #[test]
    fn scheduled_edit_prefill_round_trips_preset_crons() {
        // chip → cron → prefill → chip must rebuild the identical cron
        // for every form the schedule form supports.
        let cases = [
            (ScheduleKind::EveryDay, None, "09:00"),
            (ScheduleKind::Weekdays, None, "09:30"),
            (ScheduleKind::Weekly, Some(1), "09:05"),
            (ScheduleKind::Weekly, Some(0), "00:00"),
            (ScheduleKind::Weekly, Some(6), "23:15"),
        ];
        for (kind, weekday, time) in cases {
            let cron = schedule_chip_to_cron(kind, weekday, time).expect("valid form");
            let mut task = scheduled(Some(&cron), Some("p1"));
            task.safety_preset = Some("safe".to_string());
            let prefill = scheduled_edit_prefill(&task);
            assert_eq!(prefill.prompt, "tidy");
            assert_eq!(prefill.kind, kind, "{cron}");
            assert_eq!(prefill.weekday, weekday.unwrap_or(1), "{cron}");
            assert_eq!(prefill.time, time, "{cron}");
            assert_eq!(prefill.preset, SafetyPreset::Safe);
            let weekday_opt = (prefill.kind == ScheduleKind::Weekly).then_some(prefill.weekday);
            assert_eq!(
                schedule_chip_to_cron(prefill.kind, weekday_opt, &prefill.time),
                Ok(cron.clone()),
                "{cron}"
            );
        }
        // Sunday stored as 7 prefills as Sunday 0.
        let task = scheduled(Some("15 23 * * 7"), Some("p1"));
        let prefill = scheduled_edit_prefill(&task);
        assert_eq!(prefill.kind, ScheduleKind::Weekly);
        assert_eq!(prefill.weekday, 0);
        assert_eq!(prefill.time, "23:15");
        // Unknown/absent stored preset ids fall back to Safe, like dispatch.
        assert_eq!(prefill.preset, SafetyPreset::Safe);
    }

    #[test]
    fn scheduled_edit_prefill_falls_back_for_non_preset_crons() {
        // No cron and no stamp: the untouched-form defaults.
        let prefill = scheduled_edit_prefill(&scheduled(None, Some("p1")));
        assert_eq!(prefill.kind, ScheduleKind::EveryDay);
        assert_eq!(prefill.weekday, 1);
        assert_eq!(prefill.time, SCHEDULE_TIME_PLACEHOLDER);
        // A non-preset cron prefills like the fallback above (the
        // stored next-fire time-of-day path is TZ-dependent, like
        // `short_date`, so only the kind is asserted here).
        let prefill = scheduled_edit_prefill(&scheduled(Some("*/15 9 * * 1"), Some("p1")));
        assert_eq!(prefill.kind, ScheduleKind::EveryDay);
        assert_eq!(prefill.weekday, 1);
    }

    #[test]
    fn is_scheduled_for_project_matches_binding_only() {
        assert!(is_scheduled_for_project(&scheduled(None, Some("p1")), "p1"));
        assert!(!is_scheduled_for_project(
            &scheduled(None, Some("p2")),
            "p1"
        ));
        assert!(!is_scheduled_for_project(&scheduled(None, None), "p1"));
        assert!(!is_scheduled_for_project(&scheduled(None, Some("p1")), ""));
    }

    #[test]
    fn preset_label_for_id_maps_exact_ids_only() {
        assert_eq!(preset_label_for_id("safe"), Some("Safe"));
        assert_eq!(preset_label_for_id("standard"), Some("Standard"));
        assert_eq!(preset_label_for_id("full_access"), Some("Full access"));
        assert_eq!(preset_label_for_id(" safe "), Some("Safe"));
        assert_eq!(preset_label_for_id("garbage"), None);
        assert_eq!(preset_label_for_id(""), None);
        assert_eq!(preset_label_for_id("SAFE"), None);
    }

    #[test]
    fn short_date_is_yyyy_mm_dd_or_empty() {
        // 2026-01-15T12:00:00Z in epoch ms; local date may shift by a day,
        // so assert the shape rather than TZ-dependent digits.
        let d = short_date(1_768_478_400_000);
        assert_eq!(d.len(), 16, "got {d:?}");
        assert_eq!(d.as_bytes()[4], b'-');
        assert_eq!(d.as_bytes()[7], b'-');
        assert_eq!(d.as_bytes()[10], b' ');
        assert_eq!(d.as_bytes()[13], b':');
        assert!(d.starts_with("202"));
        assert_eq!(short_date(0), "");
        assert_eq!(short_date(-5), "");
    }
}
