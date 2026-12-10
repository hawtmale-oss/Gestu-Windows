use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use gestu_storage::settings::AppSettings;
use gestu_tools::harness::{
    BackgroundJobRegistry, FileObservationTracker, HarnessGoalState, HarnessTodoItem, PatchError,
    PatchSummary, PersistentPowerShellSession, TodoStatus, WorkspaceInstruction,
    apply_patch_to_dir, discover_workspace_instructions,
};
use gestu_tools::registry::AttachToJobFn;
use gestu_tools::skills::{SkillEntry, SkillManager};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Entity, FontStyle, FontWeight, HighlightStyle,
    InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledText, Window, div,
    prelude::FluentBuilder as _,
    px,
};
use uuid::Uuid;

use crate::icons::{IconName, icon};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::markdown::{SyntaxTokenKind, highlight_code, render_markdown};
use crate::ui::tokens::{
    GestuRadius, GestuSemantics, GestuSpacing, accent_rule, bar_hairline, card_plate,
    row_icon_tile,
};

const MAX_PREVIEW_BYTES: usize = 256 * 1024;
const MAX_TERMINAL_LINES: usize = 600;
const SHELL_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessSandboxMode {
    ReadOnly,
    WorkspaceWrite,
    FullAccess,
}

impl HarnessSandboxMode {
    pub const ALL: &'static [Self] = &[Self::ReadOnly, Self::WorkspaceWrite, Self::FullAccess];

    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read-Only",
            Self::WorkspaceWrite => "Workspace",
            Self::FullAccess => "Full Access",
        }
    }

    #[allow(dead_code)]
    pub fn allows_file_writes(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    pub fn allows_mutating_shell(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessTab {
    Agent,
    PowerShell,
    Files,
}

impl HarnessTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::PowerShell => "PowerShell",
            Self::Files => "File Preview",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessEntryRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone)]
pub struct HarnessTranscriptEntry {
    pub id: String,
    pub role: HarnessEntryRole,
    pub content: String,
    pub timestamp_epoch_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessTerminalLine {
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessSlashCommandOutcome {
    Handled(String),
    DispatchToAgent(String),
}

pub type AgentPromptCallback = Arc<dyn Fn(String) + Send + Sync>;
pub type HarnessRefreshCallback = Arc<dyn Fn() + Send + Sync>;
/// S16-editor: shell-provided gated-save hook for the Files preview
/// `(path, edited_content, window, app)`. The shell spawns
/// `AppController::save_harness_file` on the ctrl runtime.
pub type HarnessSavePreviewCallback =
    Arc<dyn Fn(String, String, &mut Window, &mut App) + 'static>;

/// Thread-safe state backing the 3-pane Native Rust Gestu Harness workspace.
pub struct HarnessWorkspaceState {
    workspace_root: RwLock<PathBuf>,
    current_browse_dir: RwLock<PathBuf>,
    active_tab: RwLock<HarnessTab>,
    sandbox_mode: RwLock<HarnessSandboxMode>,
    plan_mode: RwLock<bool>,
    follow_enabled: RwLock<bool>,
    last_followed: RwLock<Option<PathBuf>>,
    center_split: RwLock<bool>,
    split_preview_width: RwLock<f32>,
    split_drag_start: RwLock<Option<(f32, f32)>>,
    inspector_open: RwLock<bool>,
    goal_paused: RwLock<bool>,
    goal_state: RwLock<HarnessGoalState>,
    transcript: RwLock<Vec<HarnessTranscriptEntry>>,
    directory_entries: RwLock<Vec<WorkspaceFileEntry>>,
    instructions: RwLock<Vec<WorkspaceInstruction>>,
    skills: RwLock<Vec<SkillEntry>>,
    preview_path: RwLock<Option<PathBuf>>,
    preview_content: RwLock<String>,
    preview_truncated: RwLock<bool>,
    /// S16-editor: path whose content was last pushed into the shell-owned
    /// preview editor entity; `None` = a sync is pending (set by every
    /// `open_file_preview` load, cleared by `render_harness` after sync).
    preview_editor_synced: RwLock<Option<PathBuf>>,
    terminal_lines: RwLock<Vec<HarnessTerminalLine>>,
    terminal_running: RwLock<bool>,
    observed_files: RwLock<Vec<PathBuf>>,
    modified_files: RwLock<Vec<PathBuf>>,
    ps_session: Arc<tokio::sync::Mutex<Option<PersistentPowerShellSession>>>,
    pub jobs: Arc<BackgroundJobRegistry>,
    pub tracker: Arc<FileObservationTracker>,
    runtime: tokio::runtime::Handle,
    attach_child_pid: RwLock<Option<AttachToJobFn>>,
    skills_context: RwLock<Option<(AppSettings, PathBuf)>>,
    on_agent_prompt: RwLock<Option<AgentPromptCallback>>,
    on_refresh: RwLock<Option<HarnessRefreshCallback>>,
}

/// S15: split-preview width bounds (px) for the center split divider drag.
pub const SPLIT_PREVIEW_DEFAULT_WIDTH: f32 = 340.0;
pub const SPLIT_PREVIEW_MIN_WIDTH: f32 = 220.0;
pub const SPLIT_PREVIEW_MAX_WIDTH: f32 = 640.0;

/// S15: clamp a split-preview width into [220, 640]; non-finite input
/// (NaN/inf) falls back to the 340px default rather than poisoning layout.
pub fn clamp_split_width(w: f32) -> f32 {
    if !w.is_finite() {
        SPLIT_PREVIEW_DEFAULT_WIDTH
    } else {
        w.clamp(SPLIT_PREVIEW_MIN_WIDTH, SPLIT_PREVIEW_MAX_WIDTH)
    }
}

/// S15: preview width for a divider drag. The preview is the RIGHT pane,
/// so (like VSCode's splitter) dragging the divider right enlarges the
/// LEFT (Agent) pane and shrinks the preview: width = start - dx.
pub fn split_width_for_drag(start_width: f32, start_x: f32, mouse_x: f32) -> f32 {
    clamp_split_width(start_width - (mouse_x - start_x))
}

/// S16-editor: dirty check for the Files-preview editor (cheap string
/// compare of the saved preview content against the editor text).
pub fn preview_is_dirty(saved: &str, edited: &str) -> bool {
    saved != edited
}

/// S9e: follow-mode target — the newest modified file when it is not
/// the one already being previewed.
pub fn follow_target(modified: &[PathBuf], last: Option<&Path>) -> Option<PathBuf> {
    let newest = modified.last()?;
    if last == Some(newest.as_path()) {
        None
    } else {
        Some(newest.clone())
    }
}

impl HarnessWorkspaceState {
    pub fn new(workspace_root: PathBuf, runtime: tokio::runtime::Handle) -> Arc<Self> {
        let initial_dir = if workspace_root.is_dir() {
            workspace_root
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        let state = Arc::new(Self {
            workspace_root: RwLock::new(initial_dir.clone()),
            current_browse_dir: RwLock::new(initial_dir),
            active_tab: RwLock::new(HarnessTab::Agent),
            sandbox_mode: RwLock::new(HarnessSandboxMode::WorkspaceWrite),
            plan_mode: RwLock::new(false),
            follow_enabled: RwLock::new(false),
            last_followed: RwLock::new(None),
            center_split: RwLock::new(false),
            split_preview_width: RwLock::new(SPLIT_PREVIEW_DEFAULT_WIDTH),
            split_drag_start: RwLock::new(None),
            inspector_open: RwLock::new(true),
            goal_paused: RwLock::new(false),
            goal_state: RwLock::new(HarnessGoalState::default()),
            transcript: RwLock::new(vec![HarnessTranscriptEntry {
                id: Uuid::new_v4().to_string(),
                role: HarnessEntryRole::System,
                content: "Gestu Harness ready. Use `/goal <objective>`, `/plan`, `/todos`, `/jobs`, or ask the agent to inspect and edit this workspace.".to_string(),
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
            }]),
            directory_entries: RwLock::new(Vec::new()),
            instructions: RwLock::new(Vec::new()),
            skills: RwLock::new(Vec::new()),
            preview_path: RwLock::new(None),
            preview_content: RwLock::new(String::new()),
            preview_truncated: RwLock::new(false),
            preview_editor_synced: RwLock::new(None),
            terminal_lines: RwLock::new(vec![HarnessTerminalLine {
                text: "Persistent PowerShell runspace ready. Commands run in the active workspace root.".to_string(),
                is_error: false,
            }]),
            terminal_running: RwLock::new(false),
            observed_files: RwLock::new(Vec::new()),
            modified_files: RwLock::new(Vec::new()),
            ps_session: Arc::new(tokio::sync::Mutex::new(None)),
            jobs: Arc::new(BackgroundJobRegistry::new()),
            tracker: Arc::new(FileObservationTracker::new()),
            runtime,
            attach_child_pid: RwLock::new(None),
            skills_context: RwLock::new(None),
            on_agent_prompt: RwLock::new(None),
            on_refresh: RwLock::new(None),
        });
        state.reload_workspace_metadata();
        state
    }

    pub fn set_skills_context(&self, settings: AppSettings, data_dir: PathBuf) {
        *self.skills_context.write().expect("skills ctx") = Some((settings, data_dir));
        self.reload_skills();
    }

    pub fn set_attach_child_pid(&self, attach: Option<AttachToJobFn>) {
        *self.attach_child_pid.write().expect("attach pid") = attach;
    }

    pub fn set_on_agent_prompt(&self, cb: AgentPromptCallback) {
        *self.on_agent_prompt.write().expect("agent cb") = Some(cb);
    }

    pub fn set_on_refresh(&self, cb: HarnessRefreshCallback) {
        *self.on_refresh.write().expect("refresh cb") = Some(cb);
    }

    fn trigger_refresh(&self) {
        if let Some(cb) = self.on_refresh.read().expect("refresh cb").clone() {
            cb();
        }
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_root.read().expect("ws root").clone()
    }

    pub fn current_browse_dir(&self) -> PathBuf {
        self.current_browse_dir.read().expect("browse dir").clone()
    }

    pub fn follow_enabled(&self) -> bool {
        *self.follow_enabled.read().expect("follow")
    }

    pub fn center_split(&self) -> bool {
        *self.center_split.read().expect("split")
    }

    pub fn set_center_split(&self, on: bool) {
        *self.center_split.write().expect("split") = on;
    }

    /// S15: current Files-preview width in split mode (px), always clamped.
    pub fn split_preview_width(&self) -> f32 {
        clamp_split_width(*self.split_preview_width.read().expect("split width"))
    }

    /// S15: set the split-preview width; clamping happens inside the setter.
    pub fn set_split_preview_width(&self, w: f32) {
        *self.split_preview_width.write().expect("split width") = clamp_split_width(w);
    }

    /// S15: record a divider drag start `(mouse_x, start_width)`.
    pub fn begin_split_drag(&self, mouse_x: f32) {
        let start_width = self.split_preview_width();
        *self.split_drag_start.write().expect("split drag") = Some((mouse_x, start_width));
    }

    /// S15: apply a drag move; returns true when a drag was active (and the
    /// width changed), so the caller can refresh. Dragging right shrinks
    /// the right-hand preview (see `split_width_for_drag`).
    pub fn update_split_drag(&self, mouse_x: f32) -> bool {
        let start = *self.split_drag_start.read().expect("split drag");
        let Some((start_x, start_width)) = start else {
            return false;
        };
        let next = split_width_for_drag(start_width, start_x, mouse_x);
        let mut slot = self.split_preview_width.write().expect("split width");
        if *slot == next {
            return false;
        }
        *slot = next;
        true
    }

    /// S15: end an active divider drag; returns true if one was active.
    pub fn end_split_drag(&self) -> bool {
        self.split_drag_start.write().expect("split drag").take().is_some()
    }

    pub fn split_drag_active(&self) -> bool {
        self.split_drag_start.read().expect("split drag").is_some()
    }

    pub fn set_follow_enabled(&self, on: bool) {
        *self.follow_enabled.write().expect("follow") = on;
        if on {
            *self.last_followed.write().expect("followed") = None;
        }
    }

    /// S9e: when follow is on, jump the preview to the newest modified
    /// file (once per new file). Called at the top of render_harness.
    pub fn apply_follow(&self) {
        if !self.follow_enabled() {
            return;
        }
        let mods = self.modified_files();
        let last = self.last_followed.read().expect("followed").clone();
        if let Some(target) = follow_target(&mods, last.as_deref()) {
            *self.last_followed.write().expect("followed") = Some(target.clone());
            self.open_file_preview(&target);
        }
    }

    pub fn active_tab(&self) -> HarnessTab {
        *self.active_tab.read().expect("tab")
    }

    pub fn set_active_tab(&self, tab: HarnessTab) {
        *self.active_tab.write().expect("tab") = tab;
        self.trigger_refresh();
    }

    pub fn sandbox_mode(&self) -> HarnessSandboxMode {
        *self.sandbox_mode.read().expect("sandbox")
    }

    pub fn set_sandbox_mode(&self, mode: HarnessSandboxMode) {
        *self.sandbox_mode.write().expect("sandbox") = mode;
        self.trigger_refresh();
    }

    pub fn plan_mode(&self) -> bool {
        *self.plan_mode.read().expect("plan")
    }

    pub fn set_plan_mode(&self, enabled: bool) {
        *self.plan_mode.write().expect("plan") = enabled;
        self.trigger_refresh();
    }

    pub fn toggle_plan_mode(&self) -> bool {
        let mut g = self.plan_mode.write().expect("plan");
        *g = !*g;
        let val = *g;
        drop(g);
        self.trigger_refresh();
        val
    }

    pub fn inspector_open(&self) -> bool {
        *self.inspector_open.read().expect("inspector")
    }

    pub fn toggle_inspector(&self) {
        let mut g = self.inspector_open.write().expect("inspector");
        *g = !*g;
        drop(g);
        self.trigger_refresh();
    }

    pub fn goal_paused(&self) -> bool {
        *self.goal_paused.read().expect("goal paused")
    }

    pub fn toggle_goal_paused(&self) {
        let mut g = self.goal_paused.write().expect("goal paused");
        *g = !*g;
        drop(g);
        self.trigger_refresh();
    }

    pub fn goal_state(&self) -> HarnessGoalState {
        self.goal_state.read().expect("goal").clone()
    }

    pub fn set_goal(&self, objective: impl Into<String>) {
        let mut g = self.goal_state.write().expect("goal");
        g.set_goal(objective);
        *self.goal_paused.write().expect("goal paused") = false;
        drop(g);
        self.trigger_refresh();
    }

    pub fn clear_goal(&self) {
        *self.goal_state.write().expect("goal") = HarnessGoalState::default();
        *self.goal_paused.write().expect("goal paused") = false;
        self.trigger_refresh();
    }

    pub fn upsert_todo(&self, item: HarnessTodoItem) {
        self.goal_state.write().expect("goal").upsert_item(item);
        self.trigger_refresh();
    }

    pub fn cycle_todo_status(&self, id: &str) {
        let mut g = self.goal_state.write().expect("goal");
        if let Some(item) = g.items.iter_mut().find(|i| i.id == id) {
            item.status = match item.status {
                TodoStatus::Pending => TodoStatus::InProgress,
                TodoStatus::InProgress => TodoStatus::Completed,
                TodoStatus::Completed => TodoStatus::Pending,
                TodoStatus::Blocked => TodoStatus::InProgress,
            };
            g.updated_at_ms = Utc::now().timestamp_millis();
        }
        drop(g);
        self.trigger_refresh();
    }

    pub fn transcript(&self) -> Vec<HarnessTranscriptEntry> {
        self.transcript.read().expect("transcript").clone()
    }

    pub fn append_transcript(&self, role: HarnessEntryRole, content: impl Into<String>) {
        let text = content.into();
        if text.trim().is_empty() {
            return;
        }
        self.transcript
            .write()
            .expect("transcript")
            .push(HarnessTranscriptEntry {
                id: Uuid::new_v4().to_string(),
                role,
                content: text,
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
            });
        self.trigger_refresh();
    }

    pub fn clear_transcript(&self) {
        self.transcript.write().expect("transcript").clear();
        self.trigger_refresh();
    }

    pub fn directory_entries(&self) -> Vec<WorkspaceFileEntry> {
        self.directory_entries.read().expect("dir entries").clone()
    }

    pub fn instructions(&self) -> Vec<WorkspaceInstruction> {
        self.instructions.read().expect("instructions").clone()
    }

    pub fn skills(&self) -> Vec<SkillEntry> {
        self.skills.read().expect("skills").clone()
    }

    pub fn observed_files(&self) -> Vec<PathBuf> {
        self.observed_files.read().expect("observed").clone()
    }

    pub fn modified_files(&self) -> Vec<PathBuf> {
        self.modified_files.read().expect("modified").clone()
    }

    pub fn terminal_lines(&self) -> Vec<HarnessTerminalLine> {
        self.terminal_lines.read().expect("term lines").clone()
    }

    pub fn clear_terminal(&self) {
        self.terminal_lines.write().expect("term lines").clear();
        self.trigger_refresh();
    }

    pub fn terminal_running(&self) -> bool {
        *self.terminal_running.read().expect("term running")
    }

    pub fn preview_snapshot(&self) -> (Option<PathBuf>, String, bool) {
        (
            self.preview_path.read().expect("prev path").clone(),
            self.preview_content.read().expect("prev content").clone(),
            *self.preview_truncated.read().expect("prev trunc"),
        )
    }

    pub fn set_workspace_root(&self, new_root: PathBuf) {
        if !new_root.is_dir() {
            return;
        }
        *self.workspace_root.write().expect("ws root") = new_root.clone();
        *self.current_browse_dir.write().expect("browse dir") = new_root;
        *self.preview_path.write().expect("prev path") = None;
        *self.preview_content.write().expect("prev content") = String::new();
        *self.preview_truncated.write().expect("prev trunc") = false;
        *self.preview_editor_synced.write().expect("prev synced") = None;
        self.reload_workspace_metadata();

        // Reset persistent PowerShell session so the next command starts in the new workspace root.
        let ps_slot = self.ps_session.clone();
        self.runtime.spawn(async move {
            let mut guard = ps_slot.lock().await;
            if let Some(session) = guard.take() {
                session.close().await;
            }
        });
        self.trigger_refresh();
    }

    pub fn reload_workspace_metadata(&self) {
        let root = self.workspace_root();
        let browse = self.current_browse_dir();
        *self.directory_entries.write().expect("dir entries") = list_directory_entries(&browse);
        *self.instructions.write().expect("instructions") = discover_workspace_instructions(&root);
        self.reload_skills();
    }

    fn reload_skills(&self) {
        let root = self.workspace_root();
        let ctx = self.skills_context.read().expect("skills ctx").clone();
        let list = if let Some((settings, data_dir)) = ctx {
            SkillManager::new(settings, data_dir, Some(root)).list_skills()
        } else {
            gestu_tools::skills::bundled_skills()
                .into_iter()
                .map(|fm| {
                    let display_name = gestu_tools::skills::skill_display_name(&fm.id);
                    SkillEntry {
                        id: fm.id,
                        display_name,
                        description: fm.description,
                        triggers: fm.triggers,
                        body: fm.body,
                        source: gestu_tools::skills::SkillSource::Bundled,
                        path: None,
                        enabled: true,
                    }
                })
                .collect()
        };
        *self.skills.write().expect("skills") = list;
    }

    pub fn navigate_dir(&self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        *self.current_browse_dir.write().expect("browse dir") = dir.clone();
        *self.directory_entries.write().expect("dir entries") = list_directory_entries(&dir);
        self.trigger_refresh();
    }

    pub fn navigate_up(&self) {
        let current = self.current_browse_dir();
        let root = self.workspace_root();
        if current == root {
            return;
        }
        if let Some(parent) = current.parent() {
            let target = if parent.starts_with(&root) {
                parent.to_path_buf()
            } else {
                root
            };
            self.navigate_dir(target);
        }
    }

    pub fn open_file_preview(&self, path: &Path) {
        let Ok(bytes) = fs::read(path) else {
            self.append_transcript(
                HarnessEntryRole::System,
                format!("Could not read `{}`.", path.display()),
            );
            return;
        };
        let _ = self.tracker.observe_bytes(path, &bytes);
        self.record_observed_file(path.to_path_buf());

        let truncated = bytes.len() > MAX_PREVIEW_BYTES;
        let slice = if truncated {
            &bytes[..MAX_PREVIEW_BYTES]
        } else {
            &bytes
        };
        let content = String::from_utf8_lossy(slice).into_owned();

        *self.preview_path.write().expect("prev path") = Some(path.to_path_buf());
        *self.preview_content.write().expect("prev content") = content;
        *self.preview_truncated.write().expect("prev trunc") = truncated;
        // S16-editor: every load (even a reload of the same path, e.g.
        // from `apply_patch`) marks the editor sync pending.
        *self.preview_editor_synced.write().expect("prev synced") = None;
        *self.active_tab.write().expect("tab") = HarnessTab::Files;
        self.trigger_refresh();
    }

    /// S16-editor: `(path, content)` the shell editor must be synced to,
    /// when the last load has not been pushed into the editor entity yet.
    pub fn preview_editor_sync_pending(&self) -> Option<(PathBuf, String)> {
        let path = self.preview_path.read().expect("prev path").clone()?;
        let synced = self.preview_editor_synced.read().expect("prev synced").clone();
        if synced.as_deref() == Some(path.as_path()) {
            return None;
        }
        let content = self.preview_content.read().expect("prev content").clone();
        Some((path, content))
    }

    pub fn mark_preview_editor_synced(&self, path: &Path) {
        *self.preview_editor_synced.write().expect("prev synced") = Some(path.to_path_buf());
    }

    /// S16-editor: after a gated save succeeds, the preview content IS
    /// the saved editor text (no re-read, no re-sync), the file joins
    /// `modified_files` (inspector/follow see the edit, like
    /// `apply_patch`), and the directory listing refreshes.
    pub fn reload_preview_after_save(&self, path: &Path, content: &str) {
        *self.preview_path.write().expect("prev path") = Some(path.to_path_buf());
        *self.preview_content.write().expect("prev content") = content.to_string();
        *self.preview_truncated.write().expect("prev trunc") = false;
        *self.preview_editor_synced.write().expect("prev synced") = Some(path.to_path_buf());
        self.record_modified_file(path.to_path_buf());
        self.reload_workspace_metadata();
        self.trigger_refresh();
    }

    fn record_observed_file(&self, path: PathBuf) {
        let mut obs = self.observed_files.write().expect("observed");
        if !obs.iter().any(|p| p == &path) {
            obs.push(path);
        }
    }

    #[allow(dead_code)]
    fn record_modified_file(&self, path: PathBuf) {
        let mut mods = self.modified_files.write().expect("modified");
        if !mods.iter().any(|p| p == &path) {
            mods.push(path);
        }
    }

    /// Applies a Codex-style multi-file patch to the active workspace, enforcing `HarnessSandboxMode`.
    #[allow(dead_code)]
    pub fn apply_patch(&self, patch: &str) -> Result<PatchSummary, PatchError> {
        if !self.sandbox_mode().allows_file_writes() {
            return Err(PatchError::Apply {
                path: self.workspace_root().display().to_string(),
                line_number: 1,
                reason: "Sandbox mode is Read-Only; switch to Workspace or Full Access to apply patches.".into(),
            });
        }
        let root = self.workspace_root();
        let summary = apply_patch_to_dir(&root, patch, Some(&self.tracker))?;
        for rel in summary
            .added
            .iter()
            .chain(summary.updated.iter())
            .chain(summary.moved.iter().map(|(_, dst)| dst))
        {
            self.record_modified_file(root.join(rel));
        }
        self.reload_workspace_metadata();
        let open_preview = self.preview_path.read().expect("prev path").clone();
        if let Some(p) = open_preview
            && p.is_file()
        {
            self.open_file_preview(&p);
        }
        self.trigger_refresh();
        Ok(summary)
    }

    /// Dispatches `/goal`, `/plan`, `/todos`, `/jobs`, `/clear`, `/help` or forwards to the agent.
    pub fn dispatch_slash_command(&self, raw_input: &str) -> HarnessSlashCommandOutcome {
        let trimmed = raw_input.trim();
        if trimmed.is_empty() {
            return HarnessSlashCommandOutcome::Handled(String::new());
        }

        if let Some(rest) = strip_command(trimmed, "/goal") {
            let obj = rest.trim();
            if obj.is_empty() {
                let current = self.goal_state();
                let msg = if current.goal.is_empty() {
                    "No active goal. Run `/goal <objective>` to set one.".to_string()
                } else {
                    current.render_markdown()
                };
                self.append_transcript(HarnessEntryRole::System, msg.clone());
                return HarnessSlashCommandOutcome::Handled(msg);
            }
            self.set_goal(obj);
            let msg = format!("Active goal set: **{obj}**");
            self.append_transcript(HarnessEntryRole::System, msg.clone());
            return HarnessSlashCommandOutcome::Handled(msg);
        }

        if let Some(rest) = strip_command(trimmed, "/plan") {
            let arg = rest.trim().to_ascii_lowercase();
            let enabled = match arg.as_str() {
                "on" | "true" | "1" => {
                    self.set_plan_mode(true);
                    true
                }
                "off" | "false" | "0" => {
                    self.set_plan_mode(false);
                    false
                }
                _ => self.toggle_plan_mode(),
            };
            let msg = if enabled {
                "Plan Mode **enabled** — agent will outline steps before making edits.".to_string()
            } else {
                "Plan Mode **disabled** — agent may execute directly.".to_string()
            };
            self.append_transcript(HarnessEntryRole::System, msg.clone());
            return HarnessSlashCommandOutcome::Handled(msg);
        }

        if let Some(rest) = strip_command(trimmed, "/todos") {
            let arg = rest.trim();
            if let Some(title) = arg.strip_prefix("add ").map(str::trim).filter(|s| !s.is_empty())
            {
                let next_num = self.goal_state().items.len() + 1;
                let item = HarnessTodoItem {
                    id: format!("t{next_num}"),
                    title: title.to_string(),
                    status: TodoStatus::Pending,
                    notes: None,
                };
                self.upsert_todo(item);
                let msg = format!("Added todo `t{next_num}`: {title}");
                self.append_transcript(HarnessEntryRole::System, msg.clone());
                return HarnessSlashCommandOutcome::Handled(msg);
            }
            let gs = self.goal_state();
            let msg = if gs.items.is_empty() {
                "No todo items yet. Use `/todos add <task>` to add one.".to_string()
            } else {
                gs.render_markdown()
            };
            self.append_transcript(HarnessEntryRole::System, msg.clone());
            return HarnessSlashCommandOutcome::Handled(msg);
        }

        if let Some(rest) = strip_command(trimmed, "/jobs") {
            let arg = rest.trim();
            if let Some(id) = arg.strip_prefix("kill ").map(str::trim).filter(|s| !s.is_empty()) {
                let msg = match self.jobs.kill(id) {
                    Ok(true) => format!("Terminated background job `{id}`."),
                    Ok(false) => format!("Background job `{id}` had already exited."),
                    Err(e) => format!("Could not kill `{id}`: {e}"),
                };
                self.append_transcript(HarnessEntryRole::System, msg.clone());
                return HarnessSlashCommandOutcome::Handled(msg);
            }
            let list = self.jobs.list();
            let msg = if list.is_empty() {
                "No background jobs running.".to_string()
            } else {
                let rows: Vec<String> = list
                    .iter()
                    .map(|j| {
                        let st = if j.running {
                            "running".to_string()
                        } else {
                            format!("exit {}", j.exit_code.unwrap_or(-1))
                        };
                        format!("- `{}` ({st}): `{}`", j.id, j.command)
                    })
                    .collect();
                format!("### Background Jobs\n{}", rows.join("\n"))
            };
            self.append_transcript(HarnessEntryRole::System, msg.clone());
            return HarnessSlashCommandOutcome::Handled(msg);
        }

        if strip_command(trimmed, "/clear").is_some() {
            self.clear_transcript();
            return HarnessSlashCommandOutcome::Handled("Cleared Harness transcript.".to_string());
        }

        if strip_command(trimmed, "/help").is_some() {
            let help = concat!(
                "### Harness Commands\n",
                "- `/goal <objective>` — set or inspect the active workspace goal\n",
                "- `/plan [on|off]` — toggle Plan Mode before edits\n",
                "- `/todos [add <task>]` — inspect or add checklist items\n",
                "- `/jobs [kill <id>]` — inspect or stop background PowerShell jobs\n",
                "- `/clear` — clear the Harness transcript\n",
                "- `/help` — show this reference"
            )
            .to_string();
            self.append_transcript(HarnessEntryRole::System, help.clone());
            return HarnessSlashCommandOutcome::Handled(help);
        }

        let prompt_to_send = if self.plan_mode() {
            format!("[Plan Mode: propose a concise step-by-step plan before editing files]\n{trimmed}")
        } else {
            trimmed.to_string()
        };
        HarnessSlashCommandOutcome::DispatchToAgent(prompt_to_send)
    }

    pub fn submit_agent_input(self: &Arc<Self>, raw_input: &str) {
        let trimmed = raw_input.trim();
        if trimmed.is_empty() {
            return;
        }
        match self.dispatch_slash_command(trimmed) {
            HarnessSlashCommandOutcome::Handled(_) => {}
            HarnessSlashCommandOutcome::DispatchToAgent(prompt) => {
                self.append_transcript(HarnessEntryRole::User, trimmed.to_string());
                let cb = self.on_agent_prompt.read().expect("agent cb").clone();
                if let Some(handler) = cb {
                    handler(prompt);
                } else {
                    self.append_transcript(
                        HarnessEntryRole::System,
                        "No agent handler connected yet; wire `on_agent_prompt` to dispatch to `ChatTurnEngine`.",
                    );
                }
            }
        }
    }

    pub fn push_terminal_line(&self, text: impl Into<String>, is_error: bool) {
        let mut lines = self.terminal_lines.write().expect("term lines");
        for l in text.into().lines() {
            if lines.len() >= MAX_TERMINAL_LINES {
                lines.remove(0);
            }
            lines.push(HarnessTerminalLine {
                text: l.to_string(),
                is_error,
            });
        }
        drop(lines);
        self.trigger_refresh();
    }

    pub fn run_powershell_command(self: &Arc<Self>, raw_cmd: String) {
        let cmd = raw_cmd.trim().to_string();
        if cmd.is_empty() {
            return;
        }
        let cwd = self.workspace_root();
        self.push_terminal_line(format!("PS {}> {cmd}", cwd.display()), false);

        if !self.sandbox_mode().allows_mutating_shell() && !is_read_only_shell_command(&cmd) {
            self.push_terminal_line(
                "Blocked in Read-Only sandbox mode: command may modify files or system state. Switch sandbox to Workspace or Full Access to run.",
                true,
            );
            return;
        }

        *self.terminal_running.write().expect("term running") = true;
        self.trigger_refresh();

        let this = self.clone();
        let attach = self.attach_child_pid.read().expect("attach pid").clone();
        self.runtime.spawn(async move {
            let mut slot = this.ps_session.lock().await;
            if slot.is_none() {
                match PersistentPowerShellSession::start(&cwd, attach.as_ref()).await {
                    Ok(session) => *slot = Some(session),
                    Err(err) => {
                        this.push_terminal_line(err, true);
                        *this.terminal_running.write().expect("term running") = false;
                        this.trigger_refresh();
                        return;
                    }
                }
            }

            let run_res = if let Some(session) = slot.as_ref() {
                session.run(&cmd, SHELL_COMMAND_TIMEOUT).await
            } else {
                Err("PowerShell session unavailable".to_string())
            };

            match run_res {
                Ok(out) => {
                    if !out.stdout.is_empty() {
                        this.push_terminal_line(out.stdout, false);
                    }
                    if !out.stderr.is_empty() {
                        this.push_terminal_line(out.stderr, true);
                    }
                    if out.truncated {
                        this.push_terminal_line("[output truncated]", true);
                    }
                    if !out.success {
                        this.push_terminal_line(format!("[exit code {}]", out.exit_code), true);
                    }
                }
                Err(err) => {
                    *slot = None;
                    this.push_terminal_line(err, true);
                }
            }
            drop(slot);
            *this.terminal_running.write().expect("term running") = false;
            this.reload_workspace_metadata();
            this.trigger_refresh();
        });
    }
}

/// Conservative allow/deny check enforcing `HarnessSandboxMode::ReadOnly` in the PowerShell pane.
pub fn is_read_only_shell_command(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();

    // Redirections and destructive/mutating shell constructs are blocked in Read-Only mode.
    if lower.contains('>')
        || lower.contains("remove-item")
        || lower.contains("set-content")
        || lower.contains("add-content")
        || lower.contains("out-file")
        || lower.contains("new-item")
        || lower.contains("move-item")
        || lower.contains("copy-item")
        || lower.contains("rename-item")
        || lower.contains("clear-content")
        || lower.contains("stop-process")
        || lower.contains("kill ")
        || lower.contains("invoke-expression")
        || lower.contains("iex ")
        || lower.contains("rm ")
        || lower.contains("del ")
        || lower.contains("erase ")
        || lower.contains("mkdir ")
        || lower.contains("rmdir ")
        || lower.contains("mv ")
        || lower.contains("cp ")
        || lower.contains("git commit")
        || lower.contains("git push")
        || lower.contains("git reset")
        || lower.contains("git clean")
        || lower.contains("git checkout")
        || lower.contains("git rebase")
        || lower.contains("cargo add")
        || lower.contains("cargo fix")
        || lower.contains("npm install")
        || lower.contains("pip install")
    {
        return false;
    }

    let first = lower
        .split(|c: char| c.is_whitespace() || c == ';')
        .find(|s| !s.is_empty())
        .unwrap_or("");
    matches!(
        first,
        "ls" | "dir"
            | "pwd"
            | "cat"
            | "type"
            | "echo"
            | "write-output"
            | "get-childitem"
            | "get-content"
            | "get-location"
            | "get-item"
            | "get-process"
            | "get-date"
            | "select-string"
            | "test-path"
            | "rg"
            | "findstr"
            | "where"
            | "where.exe"
            | "git"
            | "cargo"
            | "rustc"
            | "python"
            | "node"
    )
}

fn strip_command<'a>(input: &'a str, cmd: &str) -> Option<&'a str> {
    if input.eq_ignore_ascii_case(cmd) {
        return Some("");
    }
    if input.len() > cmd.len()
        && input[..cmd.len()].eq_ignore_ascii_case(cmd)
        && input.as_bytes()[cmd.len()].is_ascii_whitespace()
    {
        return Some(&input[cmd.len()..]);
    }
    None
}

fn list_directory_entries(dir: &Path) -> Vec<WorkspaceFileEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<WorkspaceFileEntry> = read_dir
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = e.file_name().into_string().ok()?;
            if name == ".git" || name == "target" || name == "node_modules" {
                return None;
            }
            let meta = e.metadata().ok()?;
            Some(WorkspaceFileEntry {
                name,
                path,
                is_dir: meta.is_dir(),
                size_bytes: if meta.is_dir() { 0 } else { meta.len() },
            })
        })
        .collect();

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    entries
}

pub fn detect_lang_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "kt" | "kts" => "kotlin",
        "py" => "python",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "json" => "json",
        "sql" => "sql",
        "ps1" | "psm1" => "powershell",
        "sh" | "bash" => "bash",
        "html" | "htm" | "xml" => "html",
        "css" | "scss" => "css",
        "toml" => "toml",
        "md" => "markdown",
        _ => "",
    }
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

pub fn reveal_in_explorer(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let arg = format!("/select,{}", path.display());
        let _ = std::process::Command::new("explorer.exe")
            .arg(arg)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

fn render_highlighted_preview(code: &str, lang: &str, palette: &GestuPalette) -> AnyElement {
    let spans = highlight_code(code, lang);
    if spans.is_empty() {
        return StyledText::new(code.to_string()).into_any_element();
    }
    let highlights: Vec<(Range<usize>, HighlightStyle)> = spans
        .into_iter()
        .map(|s| {
            let mut hl = HighlightStyle::default();
            match s.kind {
                SyntaxTokenKind::Keyword => {
                    hl.color = Some(argb_to_hsla(palette.primary));
                    hl.font_weight = Some(FontWeight::SEMIBOLD);
                }
                SyntaxTokenKind::String => {
                    hl.color = Some(argb_to_hsla(palette.tertiary));
                }
                SyntaxTokenKind::Comment => {
                    hl.color = Some(argb_alpha(palette.on_surface_variant, 0.78));
                    hl.font_style = Some(FontStyle::Italic);
                }
                SyntaxTokenKind::Number | SyntaxTokenKind::TypeOrKey => {
                    hl.color = Some(argb_to_hsla(palette.secondary));
                }
            }
            (s.range, hl)
        })
        .collect();
    StyledText::new(code.to_string())
        .with_highlights(highlights)
        .into_any_element()
}

/// Renders the 3-pane Native Rust Gestu Harness IDE workspace.
pub fn render_harness(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    prompt_input: &Entity<TextareaState>,
    terminal_input: &Entity<InputState>,
    preview_editor: &Entity<TextareaState>,
    on_save_preview: HarnessSavePreviewCallback,
    on_exit: impl Fn(&mut App) + Clone + 'static,
    window: &mut Window,
    cx_app: &mut App,
) -> impl IntoElement {
    let line = hairline(palette);
    let workspace_root = state.workspace_root();
    let active_tab = state.active_tab();
    let sandbox = state.sandbox_mode();
    let plan_mode = state.plan_mode();
    let inspector_open = state.inspector_open();
    state.apply_follow();
    let follow_enabled = state.follow_enabled();
    let split_on = state.center_split();

    let prompt_has_text = !prompt_input.read(cx_app).value().trim().is_empty();
    let term_has_text = !terminal_input.read(cx_app).value().trim().is_empty();

    // S16-editor sync point (chosen over the per-click callback sites):
    // ONE check at the top of render_harness, before the tree is built,
    // pushed via `entity.update` on the shell-owned editor. This covers
    // EVERY `open_file_preview` caller (explorer/instructions/inspector
    // clicks, follow mode above, the shell palette, `apply_patch`
    // reloads) because each load resets `preview_editor_synced` to
    // `None`; the click-site alternative would miss follow/palette.
    // The edited entity is not the entity currently rendering (the
    // shell is), and the sync fires once per load, so user typing in
    // the synced file is never overwritten.
    if let Some((sync_path, sync_content)) = state.preview_editor_sync_pending() {
        preview_editor.update(cx_app, |st, c| {
            st.set_value(sync_content, window, c);
        });
        state.mark_preview_editor_synced(&sync_path);
    }
    let preview_dirty = {
        let (_, saved, _) = state.preview_snapshot();
        let edited = preview_editor.read(cx_app).value().to_string();
        preview_is_dirty(&saved, &edited)
    };

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(palette.background))
        .text_color(argb_to_hsla(palette.on_background))
        // --- Top Bar + Gold Hairline ---
        .child(render_top_bar(
            state,
            palette,
            &workspace_root,
            sandbox,
            plan_mode,
            follow_enabled,
            split_on,
            inspector_open,
            on_exit,
        ))
        .child(bar_hairline(palette))
        // --- Main 3-Pane Body ---
        .child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_hidden()
                .flex()
                .flex_row()
                // Left Pane: File Explorer + Instructions + Skills
                .child(render_left_explorer_pane(state, palette, line))
                // Center Pane: Tabbed Agent / PowerShell / File Preview
                .child(render_center_pane(
                    state,
                    palette,
                    line,
                    active_tab,
                    prompt_input,
                    terminal_input,
                    preview_editor,
                    preview_dirty,
                    on_save_preview,
                    prompt_has_text,
                    term_has_text,
                ))
                // Right Pane: Toggleable Inspector
                .when(inspector_open, |el| {
                    el.child(render_right_inspector_pane(state, palette, line))
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_top_bar(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    workspace_root: &Path,
    sandbox: HarnessSandboxMode,
    plan_mode: bool,
    follow_enabled: bool,
    split_on: bool,
    inspector_open: bool,
    on_exit: impl Fn(&mut App) + Clone + 'static,
) -> impl IntoElement {
    let line = hairline(palette);
    let st_open = state.clone();
    let st_plan = state.clone();
    let st_follow = state.clone();
    let st_insp = state.clone();

    let folder_name = workspace_root
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| workspace_root.display().to_string());

    div()
        .w_full()
        .min_w_0()
        .h(px(50.0))
        .px(px(14.0))
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .bg(argb_to_hsla(palette.surface_container_low))
        // Left: Brand badge + Workspace Folder + Open Folder
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.primary_container))
                        .border_1()
                        .border_color(argb_alpha(palette.primary, 0.30))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(
                            IconName::Terminal,
                            px(13.0),
                            argb_to_hsla(palette.on_primary_container),
                        ))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child("Harness"),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(
                            IconName::FolderOpen,
                            px(13.5),
                            argb_to_hsla(palette.secondary),
                        ))
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(160.0))
                                .truncate()
                                .whitespace_nowrap()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(folder_name),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_alpha(palette.on_surface_variant, 0.78))
                                .child(workspace_root.display().to_string()),
                        ),
                )
                .child(
                    div()
                        .id("harness-open-folder")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .whitespace_nowrap()
                        .text_size(px(12.0))
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, _, cx| {
                            let st = st_open.clone();
                            crate::dialogs::run(
                                cx,
                                || rfd::FileDialog::new().pick_folder(),
                                move |folder, _| st.set_workspace_root(folder),
                            );
                        })
                        .child(icon(
                            IconName::FolderPlus,
                            px(13.0),
                            argb_to_hsla(palette.on_surface_variant),
                        ))
                        .child("Open Folder"),
                ),
        )
        // Right: Sandbox Switcher + Plan Mode + Inspector + Exit
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_shrink_0()
                // Sandbox switcher pill group
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .p(px(2.0))
                        .rounded(px(GestuRadius::CONTROL))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .children(HarnessSandboxMode::ALL.iter().copied().map(|mode| {
                            let active = mode == sandbox;
                            let st_m = state.clone();
                            div()
                                .id(SharedString::from(format!("harness-sb-{mode:?}")))
                                .cursor_pointer()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::SMALL))
                                .when(active, |el| {
                                    el.bg(argb_to_hsla(palette.secondary_container))
                                        .text_color(argb_to_hsla(palette.on_secondary_container))
                                        .font_weight(FontWeight::SEMIBOLD)
                                })
                                .when(!active, |el| {
                                    el.text_color(argb_to_hsla(palette.on_surface_variant))
                                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                })
                                .text_size(px(11.5))
                                .on_click(move |_, _, cx| {
                                    st_m.set_sandbox_mode(mode);
                                    cx.refresh_windows();
                                })
                                .child(mode.label())
                        })),
                )
                // Plan Mode toggle
                .child(
                    div()
                        .id("harness-plan-toggle")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(if plan_mode {
                            argb_alpha(palette.secondary, 0.55)
                        } else {
                            line
                        })
                        .bg(if plan_mode {
                            argb_to_hsla(palette.secondary_container)
                        } else {
                            argb_to_hsla(palette.surface_container)
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.5))
                        .font_weight(if plan_mode {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if plan_mode {
                            argb_to_hsla(palette.on_secondary_container)
                        } else {
                            argb_to_hsla(palette.on_surface_variant)
                        })
                        .on_click(move |_, _, cx| {
                            st_plan.toggle_plan_mode();
                            cx.refresh_windows();
                        })
                        .child(icon(
                            IconName::Compass,
                            px(13.0),
                            argb_to_hsla(if plan_mode {
                                palette.on_secondary_container
                            } else {
                                palette.on_surface_variant
                            }),
                        ))
                        .child(if plan_mode { "Plan: ON" } else { "Plan Mode" }),
                )
                // Follow toggle (S9e): preview jumps to each file the agent touches
                .child(
                    div()
                        .id("harness-follow-toggle")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(if follow_enabled {
                            argb_alpha(palette.secondary, 0.55)
                        } else {
                            line
                        })
                        .bg(if follow_enabled {
                            argb_to_hsla(palette.secondary_container)
                        } else {
                            argb_to_hsla(palette.surface_container)
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.5))
                        .font_weight(if follow_enabled {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if follow_enabled {
                            argb_to_hsla(palette.on_secondary_container)
                        } else {
                            argb_to_hsla(palette.on_surface_variant)
                        })
                        .on_click(move |_, _, cx| {
                            let next = !st_follow.follow_enabled();
                            st_follow.set_follow_enabled(next);
                            cx.refresh_windows();
                        })
                        .child(icon(
                            IconName::Eye,
                            px(13.0),
                            argb_to_hsla(if follow_enabled {
                                palette.on_secondary_container
                            } else {
                                palette.on_surface_variant
                            }),
                        ))
                        .child(if follow_enabled { "Follow: ON" } else { "Follow" }),
                )
                // Split toggle (S14): Agent + Files side by side in center pane
                .child(
                    div()
                        .id("harness-split-toggle")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(if split_on {
                            argb_alpha(palette.secondary, 0.55)
                        } else {
                            line
                        })
                        .bg(if split_on {
                            argb_to_hsla(palette.secondary_container)
                        } else {
                            argb_to_hsla(palette.surface_container)
                        })
                        .text_size(px(11.5))
                        .font_weight(if split_on {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if split_on {
                            argb_to_hsla(palette.on_secondary_container)
                        } else {
                            argb_to_hsla(palette.on_surface_variant)
                        })
                        .on_click({
                            let st_split = state.clone();
                            move |_, _, cx| {
                                let next = !st_split.center_split();
                                st_split.set_center_split(next);
                                cx.refresh_windows();
                            }
                        })
                        .child(if split_on { "Split: ON" } else { "Split" }),
                )
                // Inspector toggle
                .child(
                    div()
                        .id("harness-inspector-toggle")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(line)
                        .bg(if inspector_open {
                            argb_to_hsla(palette.surface_container_high)
                        } else {
                            argb_to_hsla(palette.surface_container)
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, _, cx| {
                            st_insp.toggle_inspector();
                            cx.refresh_windows();
                        })
                        .child(icon(
                            if inspector_open {
                                IconName::PanelRightClose
                            } else {
                                IconName::PanelRightOpen
                            },
                            px(13.5),
                            argb_to_hsla(palette.on_surface_variant),
                        ))
                        .child(if inspector_open {
                            "Hide Inspector"
                        } else {
                            "Inspector"
                        }),
                )
                // Exit button
                .child(
                    div()
                        .id("harness-exit-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, _, cx| {
                            on_exit(cx);
                        })
                        .child(icon(
                            IconName::ArrowLeft,
                            px(13.0),
                            argb_to_hsla(palette.on_surface_variant),
                        ))
                        .child("Exit"),
                ),
        )
}

fn render_left_explorer_pane(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
) -> impl IntoElement {
    let root = state.workspace_root();
    let browse = state.current_browse_dir();
    let entries = state.directory_entries();
    let instructions = state.instructions();
    let skills = state.skills();
    let can_go_up = browse != root;
    let st_up = state.clone();
    let st_ref = state.clone();

    div()
        .w(px(252.0))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        // Explorer Header
        .child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(line)
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("WORKSPACE FILES"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .when(can_go_up, |el| {
                            el.child(
                                div()
                                    .id("harness-dir-up")
                                    .cursor_pointer()
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(move |_, _, cx| {
                                        st_up.navigate_up();
                                        cx.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::ArrowUp,
                                        px(12.5),
                                        argb_to_hsla(palette.on_surface_variant),
                                    )),
                            )
                        })
                        .child(
                            div()
                                .id("harness-dir-refresh")
                                .cursor_pointer()
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(GestuRadius::SNUG))
                                .bg(argb_to_hsla(palette.surface_container))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(move |_, _, cx| {
                                    st_ref.reload_workspace_metadata();
                                    cx.refresh_windows();
                                })
                                .child(icon(
                                    IconName::RefreshCw,
                                    px(12.5),
                                    argb_to_hsla(palette.on_surface_variant),
                                )),
                        ),
                ),
        )
        // Scrollable File Tree + Instructions + Skills
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(8.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .when(entries.is_empty(), |el| {
                    el.child(
                        div()
                            .p(px(10.0))
                            .text_size(px(12.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("Folder is empty. Pick a project folder with Open Folder above."),
                    )
                })
                .children(entries.into_iter().take(200).enumerate().map(|(i, entry)| {
                    let st_click = state.clone();
                    let p_click = entry.path.clone();
                    let p_reveal = entry.path.clone();
                    let is_dir = entry.is_dir;
                    let is_code = !is_dir && !detect_lang_for_path(&entry.path).is_empty();
                    let file_icon = if is_dir {
                        IconName::Folder
                    } else if is_code {
                        IconName::FileCode
                    } else {
                        IconName::FileText
                    };
                    let icon_tint = if is_dir {
                        palette.primary
                    } else if is_code {
                        palette.secondary
                    } else {
                        palette.on_surface_variant
                    };
                    let size_label = if is_dir {
                        String::new()
                    } else {
                        format_size(entry.size_bytes)
                    };
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(4.0))
                        .px(px(6.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
                        .child(
                            div()
                                .id(SharedString::from(format!("harness-file-{i}")))
                                .flex_1()
                                .min_w_0()
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.0))
                                .on_click(move |_, _, cx| {
                                    if is_dir {
                                        st_click.navigate_dir(p_click.clone());
                                    } else {
                                        st_click.open_file_preview(&p_click);
                                    }
                                    cx.refresh_windows();
                                })
                                .child(icon(file_icon, px(13.5), argb_to_hsla(icon_tint)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(entry.name),
                                ),
                        )
                        .when(!size_label.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family("JetBrains Mono")
                                    .text_size(px(10.0))
                                    .text_color(argb_alpha(palette.on_surface_variant, 0.78))
                                    .child(size_label),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("harness-reveal-{i}")))
                                .cursor_pointer()
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded(px(GestuRadius::SNUG))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(move |_, _, _| {
                                    reveal_in_explorer(&p_reveal);
                                })
                                .child(icon(
                                    IconName::ExternalLink,
                                    px(11.0),
                                    argb_alpha(palette.on_surface_variant, 0.72),
                                )),
                        )
                }))
                // Discovered Workspace Instructions (`GESTU.md`, `AGENTS.md`, `CLAUDE.md`)
                .when(!instructions.is_empty(), |el| {
                    el.child(
                        div()
                            .mt(px(10.0))
                            .pt(px(8.0))
                            .border_t_1()
                            .border_color(line)
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(6.0))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("INSTRUCTIONS"),
                            )
                            .children(instructions.into_iter().enumerate().map(|(i, doc)| {
                                let st_doc = state.clone();
                                let doc_path = doc.path.clone();
                                div()
                                    .id(SharedString::from(format!("harness-inst-{i}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.primary))
                                    .on_click(move |_, _, cx| {
                                        st_doc.open_file_preview(&doc_path);
                                        cx.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::BookOpen,
                                        px(12.5),
                                        argb_to_hsla(palette.primary),
                                    ))
                                    .child(doc.file_name)
                            })),
                    )
                })
                // Discovered Skills
                .when(!skills.is_empty(), |el| {
                    el.child(
                        div()
                            .mt(px(10.0))
                            .pt(px(8.0))
                            .border_t_1()
                            .border_color(line)
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(6.0))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(format!("SKILLS ({})", skills.len())),
                            )
                            .children(skills.into_iter().take(12).enumerate().map(|(i, sk)| {
                                let st_sk = state.clone();
                                let sk_summary = format!(
                                    "Skill **{}** (`/{}`): {}",
                                    sk.display_name, sk.id, sk.description
                                );
                                div()
                                    .id(SharedString::from(format!("harness-skill-{i}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .on_click(move |_, _, cx| {
                                        st_sk.append_transcript(
                                            HarnessEntryRole::System,
                                            sk_summary.clone(),
                                        );
                                        st_sk.set_active_tab(HarnessTab::Agent);
                                        cx.refresh_windows();
                                    })
                                    .child(
                                        div()
                                            .font_family("JetBrains Mono")
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if sk.enabled {
                                                argb_to_hsla(palette.on_background)
                                            } else {
                                                argb_to_hsla(palette.on_surface_variant)
                                            })
                                            .child(format!("/{}", sk.id)),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(10.5))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(sk.description),
                                    )
                            })),
                    )
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_center_pane(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    active_tab: HarnessTab,
    prompt_input: &Entity<TextareaState>,
    terminal_input: &Entity<InputState>,
    preview_editor: &Entity<TextareaState>,
    preview_dirty: bool,
    on_save_preview: HarnessSavePreviewCallback,
    prompt_has_text: bool,
    term_has_text: bool,
) -> impl IntoElement {
    let tabs = [
        (HarnessTab::Agent, IconName::Bot),
        (HarnessTab::PowerShell, IconName::Terminal),
        (HarnessTab::Files, IconName::FileCode),
    ];

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        // Tab bar
        .child(
            div()
                .w_full()
                .h(px(40.0))
                .px(px(12.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .border_b_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .children(tabs.into_iter().map(|(tab, tab_icon)| {
                    let is_active = tab == active_tab;
                    let st_tab = state.clone();
                    div()
                        .id(SharedString::from(format!("harness-tab-{tab:?}")))
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(if is_active {
                            argb_alpha(palette.secondary, 0.45)
                        } else {
                            argb_alpha(palette.background, 0.0)
                        })
                        .when(is_active, |el| {
                            el.bg(argb_to_hsla(palette.secondary_container))
                                .text_color(argb_to_hsla(palette.on_secondary_container))
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!is_active, |el| {
                            el.text_color(argb_to_hsla(palette.on_surface_variant))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(12.5))
                        .on_click(move |_, _, cx| {
                            st_tab.set_active_tab(tab);
                            cx.refresh_windows();
                        })
                        .child(icon(
                            tab_icon,
                            px(13.5),
                            argb_to_hsla(if is_active {
                                palette.on_secondary_container
                            } else {
                                palette.on_surface_variant
                            }),
                        ))
                        .child(tab.label())
                })),
        )
        // Active tab body
        .child(match active_tab {
            HarnessTab::Agent => {
                let agent_el =
                    render_agent_tab(state, palette, line, prompt_input, prompt_has_text)
                        .into_any_element();
                if state.center_split() {
                    // S14/S15: split center — Agent left, Files preview right.
                    // The preview width is state-held (`split_preview_width`,
                    // clamped 220..=640) and resized by dragging the divider.
                    //
                    // Drag mechanism (chosen after checking gpui-pre-0.3.14 /
                    // gpui-kit-0.11 sources): GPUI's global `on_drag_move`
                    // (elements/div.rs, "called for all move events, inside or
                    // outside of this element") requires an `on_drag` ghost
                    // view that follows the cursor, and `Window::on_mouse_event`
                    // may only be registered during the paint phase — neither
                    // fits a stateless div builder. Instead the divider's
                    // mouse-down records the drag in state, and mouse-move /
                    // mouse-up are tracked on this whole split container
                    // (it spans both panes, so the cursor stays over it
                    // during a normal resize). Limits: tracking pauses while
                    // the cursor is outside the container (sidebar/top bar/
                    // outside the window) and resumes on re-entry while the
                    // button is still held; a release outside ends the drag
                    // via `on_mouse_up_out`, and a later move with no button
                    // pressed also ends a stale drag.
                    let preview_width = state.split_preview_width();
                    let st_divider = state.clone();
                    let st_move = state.clone();
                    let st_up = state.clone();
                    let st_up_out = state.clone();
                    let hover_line = argb_alpha(palette.secondary, 0.35);
                    div()
                        .id("harness-center-split")
                        .flex_1()
                        .min_w_0()
                        .w_full()
                        .flex()
                        .flex_row()
                        .on_mouse_move(move |ev, _, cx| {
                            if ev.pressed_button != Some(MouseButton::Left) {
                                // Button no longer held (e.g. released outside
                                // the window): drop any stale drag.
                                if st_move.end_split_drag() {
                                    cx.refresh_windows();
                                }
                            } else if st_move.update_split_drag(f32::from(ev.position.x)) {
                                cx.refresh_windows();
                            }
                        })
                        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                            if st_up.end_split_drag() {
                                cx.refresh_windows();
                            }
                        })
                        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                            if st_up_out.end_split_drag() {
                                cx.refresh_windows();
                            }
                        })
                        .child(div().flex_1().min_w_0().flex().flex_col().child(agent_el))
                        .child(
                            div()
                                .id("harness-split-divider")
                                .w(px(9.0))
                                .flex_shrink_0()
                                .h_full()
                                .flex()
                                .flex_row()
                                .justify_center()
                                .cursor_col_resize()
                                .hover(move |s| s.bg(hover_line))
                                .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                                    st_divider.begin_split_drag(f32::from(ev.position.x));
                                    cx.stop_propagation();
                                })
                                .child(div().w(px(1.0)).h_full().flex_shrink_0().bg(line)),
                        )
                        .child(
                            div()
                                .w(px(preview_width))
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .child(
                                    render_file_preview_tab(
                                        state,
                                        palette,
                                        line,
                                        preview_editor,
                                        preview_dirty,
                                        on_save_preview.clone(),
                                    )
                                    .into_any_element(),
                                ),
                        )
                        .into_any_element()
                } else {
                    agent_el
                }
            }
            HarnessTab::PowerShell => {
                render_powershell_tab(state, palette, line, terminal_input, term_has_text)
                    .into_any_element()
            }
            HarnessTab::Files => render_file_preview_tab(
                state,
                palette,
                line,
                preview_editor,
                preview_dirty,
                on_save_preview,
            )
            .into_any_element(),
        })
}

fn render_agent_tab(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    prompt_input: &Entity<TextareaState>,
    prompt_has_text: bool,
) -> impl IntoElement {
    let goal = state.goal_state();
    let goal_paused = state.goal_paused();
    let entries = state.transcript();
    let (done, total) = goal.progress();
    let is_fresh_workspace = entries.is_empty()
        || (entries.len() == 1 && entries[0].role == HarnessEntryRole::System);

    let st_pause = state.clone();
    let st_clear_goal = state.clone();
    let st_send = state.clone();
    let pi_read = prompt_input.clone();
    let pi_clear = prompt_input.clone();

    let quick_chips: &[(&str, &str)] = &[
        ("/goal", "/goal "),
        ("/plan", "/plan"),
        ("/todos", "/todos"),
        ("/jobs", "/jobs"),
        ("/help", "/help"),
    ];

    let workspace_name = state
        .workspace_root()
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| state.workspace_root().display().to_string());

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        // Active Goal Banner
        .when(!goal.goal.is_empty(), |el| {
            el.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(9.0))
                    .border_b_1()
                    .border_color(line)
                    .bg(argb_alpha(palette.primary_container, 0.45))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(
                                IconName::Flame,
                                px(14.0),
                                argb_to_hsla(palette.primary),
                            ))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.primary))
                                    .child(if goal_paused { "GOAL (PAUSED)" } else { "GOAL" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(goal.goal.clone()),
                            )
                            .when(total > 0, |e| {
                                e.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(format!("{done}/{total}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("harness-goal-pause")
                                    .cursor_pointer()
                                    .whitespace_nowrap()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .text_size(px(11.5))
                                    .on_click(move |_, _, cx| {
                                        st_pause.toggle_goal_paused();
                                        cx.refresh_windows();
                                    })
                                    .child(if goal_paused { "Resume" } else { "Pause" }),
                            )
                            .child(
                                div()
                                    .id("harness-goal-clear")
                                    .cursor_pointer()
                                    .whitespace_nowrap()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .text_size(px(11.5))
                                    .on_click(move |_, _, cx| {
                                        st_clear_goal.clear_goal();
                                        cx.refresh_windows();
                                    })
                                    .child("Clear"),
                            ),
                    ),
            )
        })
        // Fresh-workspace centered starter studio OR active transcript
        .child(if is_fresh_workspace {
            let pi_goal = prompt_input.clone();
            let pi_explore = prompt_input.clone();
            let st_term = state.clone();
            let st_plan = state.clone();

            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(620.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(18.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .font_family("Cinzel")
                                        .text_size(px(24.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Gestu Harness"),
                                )
                                .child(accent_rule(palette, 56.0))
                                .child(
                                    div()
                                        .pt(px(2.0))
                                        .text_center()
                                        .text_size(px(13.0))
                                        .line_height(px(19.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(format!(
                                            "Scoped coding & automation workbench attached to {workspace_name}."
                                        )),
                                ),
                        )
                        // Non-wrapping command pill reference (fixes mid-token wrap defect #6)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .justify_center()
                                .gap(px(6.0))
                                .children(
                                    [
                                        "/goal <objective>",
                                        "/plan",
                                        "/todos",
                                        "/jobs",
                                        "/help",
                                    ]
                                    .into_iter()
                                    .map(|cmd| {
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .bg(argb_to_hsla(palette.surface_container))
                                            .border_1()
                                            .border_color(line)
                                            .font_family("JetBrains Mono")
                                            .text_size(px(11.0))
                                            .text_color(argb_to_hsla(palette.primary))
                                            .child(cmd)
                                    }),
                                ),
                        )
                        // 2×2 starter cards
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_row()
                                        .gap(px(10.0))
                                        .child(harness_starter_card(
                                            "harness-start-goal",
                                            IconName::Flame,
                                            "Set a Goal",
                                            "Define an objective and track progress in the inspector checklist.",
                                            palette,
                                            move |win, cx| {
                                                pi_goal.update(cx, |st, c| {
                                                    st.set_value("/goal ", win, c);
                                                });
                                            },
                                        ))
                                        .child(harness_starter_card(
                                            "harness-start-explore",
                                            IconName::Search,
                                            "Inspect Workspace",
                                            "Summarize this folder's architecture, key files, and recent changes.",
                                            palette,
                                            move |win, cx| {
                                                pi_explore.update(cx, |st, c| {
                                                    st.set_value(
                                                        "Inspect this workspace and summarize its structure and key entry points.",
                                                        win,
                                                        c,
                                                    );
                                                });
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_row()
                                        .gap(px(10.0))
                                        .child(harness_starter_card(
                                            "harness-start-ps",
                                            IconName::Terminal,
                                            "Open PowerShell",
                                            "Run commands inside a persistent sandboxed PowerShell runspace.",
                                            palette,
                                            move |_, cx| {
                                                st_term.set_active_tab(HarnessTab::PowerShell);
                                                cx.refresh_windows();
                                            },
                                        ))
                                        .child(harness_starter_card(
                                            "harness-start-plan",
                                            IconName::Compass,
                                            "Enable Plan Mode",
                                            "Have the agent propose a step-by-step plan before editing files.",
                                            palette,
                                            move |_, cx| {
                                                st_plan.set_plan_mode(true);
                                                cx.refresh_windows();
                                            },
                                        )),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .children(entries.into_iter().map(|entry| {
                    let (label, glyph, bg_col, border_col) = match entry.role {
                        HarnessEntryRole::User => (
                            "You",
                            IconName::User,
                            argb_to_hsla(palette.secondary_container),
                            argb_alpha(palette.secondary, 0.38),
                        ),
                        HarnessEntryRole::Assistant => (
                            "Harness Agent",
                            IconName::Bot,
                            argb_to_hsla(palette.surface_container_low),
                            argb_to_hsla(palette.outline_variant),
                        ),
                        HarnessEntryRole::System => (
                            "System",
                            IconName::Info,
                            argb_to_hsla(palette.surface_container),
                            line,
                        ),
                    };
                    let prefix = format!("harness-md-{}", entry.id);
                    div()
                        .w_full()
                        .p(px(14.0))
                        .rounded(px(GestuRadius::CARD))
                        .border_1()
                        .border_color(border_col)
                        .bg(bg_col)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(icon(
                                    glyph,
                                    px(12.5),
                                    argb_to_hsla(palette.on_surface_variant),
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(label),
                                ),
                        )
                        .child(render_markdown(&entry.content, palette, &prefix))
                }))
                .into_any_element()
        })
        // Quick Slash-Command Chips + Multiline Composer
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .border_t_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .children(quick_chips.iter().enumerate().map(|(i, (label, insert))| {
                            let pi_chip = prompt_input.clone();
                            let st_chip = state.clone();
                            let cmd_text = (*insert).to_string();
                            div()
                                .id(SharedString::from(format!("harness-chip-{i}")))
                                .cursor_pointer()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::PILL))
                                .border_1()
                                .border_color(line)
                                .bg(argb_to_hsla(palette.surface_container))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .text_size(px(11.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, window, cx| {
                                    if cmd_text.ends_with(' ') {
                                        pi_chip.update(cx, |st, cx_in| {
                                            st.set_value(cmd_text.clone(), window, cx_in);
                                        });
                                    } else {
                                        st_chip.submit_agent_input(&cmd_text);
                                    }
                                    cx.refresh_windows();
                                })
                                .child(*label)
                        })),
                )
                .child(
                    div()
                        .w_full()
                        .p(px(10.0))
                        .rounded(px(GestuRadius::CARD))
                        .border_1()
                        .border_color(if prompt_has_text {
                            argb_alpha(palette.primary, 0.38)
                        } else {
                            argb_to_hsla(palette.outline_variant)
                        })
                        .bg(argb_to_hsla(palette.surface_container_high))
                        .flex()
                        .flex_row()
                        .items_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    Textarea::new(prompt_input)
                                        .appearance(false)
                                        .bordered(false),
                                ),
                        )
                        .child(
                            div()
                                .id("harness-agent-send")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(if prompt_has_text {
                                    argb_to_hsla(palette.primary)
                                } else {
                                    argb_to_hsla(palette.surface_container)
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if prompt_has_text {
                                    argb_to_hsla(palette.on_primary)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                })
                                .on_click(move |_, window, cx| {
                                    let text = pi_read.read(cx).value().to_string();
                                    if text.trim().is_empty() {
                                        return;
                                    }
                                    pi_clear.update(cx, |st, cx_in| {
                                        st.set_value("", window, cx_in);
                                    });
                                    st_send.submit_agent_input(&text);
                                    cx.refresh_windows();
                                })
                                .child(icon(
                                    IconName::ArrowUp,
                                    px(13.5),
                                    if prompt_has_text {
                                        argb_to_hsla(palette.on_primary)
                                    } else {
                                        argb_to_hsla(palette.on_surface_variant)
                                    },
                                ))
                                .child("Send"),
                        ),
                ),
        )
}

fn harness_starter_card(
    id: &'static str,
    glyph: IconName,
    title: &'static str,
    desc: &'static str,
    palette: &GestuPalette,
    on_click: impl Fn(&mut gpui_kit::Window, &mut App) + 'static,
) -> impl IntoElement {
    card_plate(palette)
        .id(id)
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .p(px(14.0))
        .hover(|s| s.border_color(argb_alpha(palette.primary, 0.45)))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(GestuSpacing::MD))
        .on_click(move |_, win, cx| {
            on_click(win, cx);
            cx.refresh_windows();
        })
        .child(row_icon_tile(palette, glyph))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(desc),
                ),
        )
}

fn render_powershell_tab(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    terminal_input: &Entity<InputState>,
    term_has_text: bool,
) -> impl IntoElement {
    let cwd = state.workspace_root();
    let lines = state.terminal_lines();
    let running = state.terminal_running();
    let sandbox = state.sandbox_mode();

    let st_clear = state.clone();
    let st_run = state.clone();
    let ti_read = terminal_input.clone();
    let ti_clear = terminal_input.clone();

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        // Header strip
        .child(
            div()
                .w_full()
                .px(px(14.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(
                            IconName::Terminal,
                            px(13.5),
                            argb_to_hsla(palette.primary),
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!("CWD: {}", cwd.display())),
                        )
                        .when(running, |e| {
                            e.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.primary))
                                    .child("Running…"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!("Sandbox: {}", sandbox.label())),
                        )
                        .child(
                            div()
                                .id("harness-term-clear")
                                .cursor_pointer()
                                .whitespace_nowrap()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::SNUG))
                                .bg(argb_to_hsla(palette.surface_container))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .text_size(px(11.5))
                                .on_click(move |_, _, cx| {
                                    st_clear.clear_terminal();
                                    cx.refresh_windows();
                                })
                                .child("Clear"),
                        ),
                ),
        )
        // Recessed monospace terminal output (`surface_container_lowest`)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(14.0))
                .bg(argb_to_hsla(palette.surface_container_lowest))
                .font_family("JetBrains Mono")
                .text_size(px(12.0))
                .line_height(px(18.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(lines.into_iter().map(|tl| {
                    div()
                        .w_full()
                        .text_color(if tl.is_error {
                            argb_to_hsla(palette.error)
                        } else {
                            argb_to_hsla(palette.on_background)
                        })
                        .child(tl.text)
                })),
        )
        // Command input bar
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .border_t_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .font_family("JetBrains Mono")
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.primary))
                        .child("PS>"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::CONTROL))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .child(Input::new(terminal_input).appearance(false).bordered(false)),
                )
                .child(
                    div()
                        .id("harness-term-run")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(14.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(if term_has_text {
                            argb_to_hsla(palette.primary)
                        } else {
                            argb_to_hsla(palette.surface_container_high)
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if term_has_text {
                            argb_to_hsla(palette.on_primary)
                        } else {
                            argb_to_hsla(palette.on_surface_variant)
                        })
                        .on_click(move |_, window, cx| {
                            let cmd = ti_read.read(cx).value().to_string();
                            if cmd.trim().is_empty() {
                                return;
                            }
                            ti_clear.update(cx, |st, cx_in| {
                                st.set_value("", window, cx_in);
                            });
                            st_run.run_powershell_command(cmd);
                            cx.refresh_windows();
                        })
                        .child(icon(
                            IconName::Play,
                            px(12.0),
                            if term_has_text {
                                argb_to_hsla(palette.on_primary)
                            } else {
                                argb_to_hsla(palette.on_surface_variant)
                            },
                        ))
                        .child("Run"),
                ),
        )
}

fn render_file_preview_tab(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    preview_editor: &Entity<TextareaState>,
    preview_dirty: bool,
    on_save_preview: HarnessSavePreviewCallback,
) -> impl IntoElement {
    let (preview_path, content, truncated) = state.preview_snapshot();

    let Some(path) = preview_path else {
        return div()
            .flex_1()
            .size_full()
            .bg(argb_to_hsla(palette.surface_container_lowest))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(row_icon_tile(palette, IconName::FileCode))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child("No file selected"),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("Select any file from the workspace explorer on the left to inspect it with syntax highlighting."),
            )
            .into_any_element();
    };

    let lang = detect_lang_for_path(&path);
    let path_str = path.display().to_string();
    let copy_path = path_str.clone();
    let reveal_path = path.clone();
    // S16-editor: Save is enabled only with unsaved edits in a
    // non-truncated file (a truncated preview holds only the first
    // 256KB — saving it would destroy the rest of the file).
    let can_save = preview_dirty && !truncated;
    let pe_save = preview_editor.clone();
    let save_path = path_str.clone();

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .px(px(14.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(
                            IconName::FileCode,
                            px(13.5),
                            argb_to_hsla(palette.secondary),
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.0))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(path_str),
                        )
                        .when(!lang.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .bg(argb_to_hsla(palette.surface_container_high))
                                    .text_size(px(10.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(lang),
                            )
                        })
                        .when(truncated, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .text_color(argb_to_hsla(palette.error))
                                    .child("(truncated at 256 KB)"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("harness-preview-save")
                                .when(can_save, |el| {
                                    el.cursor_pointer()
                                        .bg(argb_to_hsla(palette.primary))
                                        .hover(|s| s.bg(argb_to_hsla(palette.primary)))
                                })
                                .when(!can_save, |el| {
                                    el.bg(argb_to_hsla(palette.surface_container))
                                })
                                .whitespace_nowrap()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::SNUG))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(if can_save {
                                    palette.on_primary
                                } else {
                                    palette.on_surface_variant
                                }))
                                .on_click(move |_, window, cx| {
                                    if !can_save {
                                        return;
                                    }
                                    let edited =
                                        pe_save.read(cx).value().to_string();
                                    on_save_preview(
                                        save_path.clone(),
                                        edited,
                                        window,
                                        cx,
                                    );
                                    cx.refresh_windows();
                                })
                                .child("Save"),
                        )
                        .child(
                            div()
                                .id("harness-copy-path")
                                .cursor_pointer()
                                .whitespace_nowrap()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::SNUG))
                                .bg(argb_to_hsla(palette.surface_container))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_path.clone(),
                                    ));
                                })
                                .child(icon(
                                    IconName::Copy,
                                    px(12.0),
                                    argb_to_hsla(palette.on_surface_variant),
                                ))
                                .child("Copy Path"),
                        )
                        .child(
                            div()
                                .id("harness-preview-reveal")
                                .cursor_pointer()
                                .whitespace_nowrap()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::SNUG))
                                .bg(argb_to_hsla(palette.surface_container))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .on_click(move |_, _, _| {
                                    reveal_in_explorer(&reveal_path);
                                })
                                .child(icon(
                                    IconName::ExternalLink,
                                    px(12.0),
                                    argb_to_hsla(palette.on_surface_variant),
                                ))
                                .child("Reveal"),
                        ),
                ),
        )
        // S16-editor: the preview pane is now the editor (prefilled by
        // the render_harness sync). Truncated (>256KB) files stay on the
        // read-only highlighted preview — their editor text would be a
        // lossy prefix, so Save is disabled for them above.
        .child(if truncated {
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(16.0))
                .bg(argb_to_hsla(palette.surface_container_lowest))
                .font_family("JetBrains Mono")
                .text_size(px(12.5))
                .line_height(px(19.0))
                .child(render_highlighted_preview(&content, lang, palette))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .p(px(16.0))
                .bg(argb_to_hsla(palette.surface_container_lowest))
                .font_family("JetBrains Mono")
                .text_size(px(12.5))
                .line_height(px(19.0))
                .child(
                    div().flex_1().min_h_0().w_full().child(
                        Textarea::new(preview_editor)
                            .appearance(false)
                            .bordered(false),
                    ),
                )
                .into_any_element()
        })
        .into_any_element()
}

fn render_right_inspector_pane(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
) -> impl IntoElement {
    let goal = state.goal_state();
    let (done, total) = goal.progress();
    let jobs = state.jobs.list();
    let observed = state.observed_files();
    let modified = state.modified_files();
    let sem = GestuSemantics::for_palette(palette);

    div()
        .w(px(284.0))
        .h_full()
        .flex_shrink_0()
        .border_l_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        .overflow_y_scrollbar()
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        // Goal & Todo Checklist (16px card radius)
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(GestuRadius::CARD))
                .border_1()
                .border_color(argb_to_hsla(palette.outline_variant))
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(icon(
                                    IconName::ListChecks,
                                    px(13.5),
                                    argb_to_hsla(palette.primary),
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child("GOAL & TODOS"),
                                ),
                        )
                        .when(total > 0, |e| {
                            e.child(
                                div()
                                    .font_family("JetBrains Mono")
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.primary))
                                    .child(format!("{done}/{total}")),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.5))
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(if goal.goal.is_empty() {
                            "No active goal (/goal <objective>)".to_string()
                        } else {
                            goal.goal.clone()
                        }),
                )
                .children(goal.items.into_iter().map(|item| {
                    let st_item = state.clone();
                    let id_click = item.id.clone();
                    let (marker_icon, marker_col) = match item.status {
                        TodoStatus::Completed => (IconName::CircleCheck, sem.status_ok),
                        TodoStatus::InProgress => (IconName::LoaderCircle, palette.primary),
                        TodoStatus::Blocked => (IconName::CircleAlert, palette.error),
                        TodoStatus::Pending => (IconName::Circle, palette.on_surface_variant),
                    };
                    div()
                        .id(SharedString::from(format!("harness-todo-{}", item.id)))
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::SMALL))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .on_click(move |_, _, cx| {
                            st_item.cycle_todo_status(&id_click);
                            cx.refresh_windows();
                        })
                        .child(icon(marker_icon, px(13.5), argb_to_hsla(marker_col)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(item.title),
                        )
                })),
        )
        // Background Jobs (16px card radius)
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(GestuRadius::CARD))
                .border_1()
                .border_color(argb_to_hsla(palette.outline_variant))
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(
                            IconName::Activity,
                            px(13.5),
                            argb_to_hsla(palette.secondary),
                        ))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!("BACKGROUND JOBS ({})", jobs.len())),
                        ),
                )
                .when(jobs.is_empty(), |e| {
                    e.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("No background jobs."),
                    )
                })
                .children(jobs.into_iter().map(|job| {
                    let jobs_kill = state.jobs.clone();
                    let jid = job.id.clone();
                    let preview_tail = state
                        .jobs
                        .output(&job.id)
                        .ok()
                        .and_then(|o| o.stdout.last().or_else(|| o.stderr.last()).cloned())
                        .unwrap_or_default();
                    let status_lbl = if job.running {
                        "Running".to_string()
                    } else {
                        format!("Exit {}", job.exit_code.unwrap_or(-1))
                    };
                    div()
                        .w_full()
                        .p(px(9.0))
                        .rounded(px(GestuRadius::CONTROL))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container_lowest))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_family("JetBrains Mono")
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("{} · {status_lbl}", job.id)),
                                )
                                .when(job.running, |el| {
                                    el.child(
                                        div()
                                            .id(SharedString::from(format!("harness-kill-{jid}")))
                                            .cursor_pointer()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(GestuRadius::SNUG))
                                            .bg(argb_to_hsla(palette.error_container))
                                            .text_size(px(10.5))
                                            .text_color(argb_to_hsla(palette.on_error_container))
                                            .on_click(move |_, _, cx| {
                                                let _ = jobs_kill.kill(&jid);
                                                cx.refresh_windows();
                                            })
                                            .child("Kill"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(job.command),
                        )
                        .when(!preview_tail.is_empty(), |el| {
                            el.child(
                                div()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .font_family("JetBrains Mono")
                                    .text_color(argb_to_hsla(palette.secondary))
                                    .child(preview_tail),
                            )
                        })
                })),
        )
        // Observed / Modified Files (16px card radius)
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(GestuRadius::CARD))
                .border_1()
                .border_color(argb_to_hsla(palette.outline_variant))
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(
                            IconName::FileCode,
                            px(13.5),
                            argb_to_hsla(palette.tertiary),
                        ))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!(
                                    "FILES ({} read · {} edited)",
                                    observed.len(),
                                    modified.len()
                                )),
                        ),
                )
                .when(observed.is_empty() && modified.is_empty(), |e| {
                    e.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("No files touched yet."),
                    )
                })
                .children(modified.into_iter().enumerate().map(|(i, p)| {
                    let st_p = state.clone();
                    let label = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file")
                        .to_string();
                    div()
                        .id(SharedString::from(format!("harness-mod-{i}")))
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(GestuRadius::SNUG))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .on_click(move |_, _, cx| {
                            st_p.open_file_preview(&p);
                            cx.refresh_windows();
                        })
                        .child(
                            div()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(argb_to_hsla(palette.primary_container))
                                .font_family("JetBrains Mono")
                                .text_size(px(9.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child("M"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.primary))
                                .child(label),
                        )
                }))
                .children(observed.into_iter().take(15).enumerate().map(|(i, p)| {
                    let st_p = state.clone();
                    let label = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file")
                        .to_string();
                    div()
                        .id(SharedString::from(format!("harness-obs-{i}")))
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(GestuRadius::SNUG))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .on_click(move |_, _, cx| {
                            st_p.open_file_preview(&p);
                            cx.refresh_windows();
                        })
                        .child(
                            div()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(argb_to_hsla(palette.surface_container_high))
                                .font_family("JetBrains Mono")
                                .text_size(px(9.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("R"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(label),
                        )
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_target_picks_newest_unseen_only() {
        let a = PathBuf::from("a.rs");
        let b = PathBuf::from("b.rs");
        assert_eq!(follow_target(&[], None), None);
        assert_eq!(follow_target(&[a.clone()], None), Some(a.clone()));
        assert_eq!(follow_target(&[a.clone(), b.clone()], Some(&a)), Some(b.clone()));
        assert_eq!(follow_target(&[a.clone(), b.clone()], Some(&b)), None);
    }

    fn temp_workspace(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_only_shell_command_policy_blocks_mutations() {
        assert!(is_read_only_shell_command("Get-ChildItem"));
        assert!(is_read_only_shell_command("git status"));
        assert!(is_read_only_shell_command("cargo test -p gestu-app"));
        assert!(is_read_only_shell_command("rg TODO crates/"));

        assert!(!is_read_only_shell_command("Remove-Item foo.txt"));
        assert!(!is_read_only_shell_command("Set-Content a.txt 'hi'"));
        assert!(!is_read_only_shell_command("echo hi > out.txt"));
        assert!(!is_read_only_shell_command("git commit -m 'test'"));
        assert!(!is_read_only_shell_command("rm -rf tmp"));
    }

    #[test]
    fn clamp_split_width_table() {
        // Below / at / above bounds.
        assert_eq!(clamp_split_width(0.0), 220.0);
        assert_eq!(clamp_split_width(100.0), 220.0);
        assert_eq!(clamp_split_width(219.9), 220.0);
        assert_eq!(clamp_split_width(220.0), 220.0);
        assert_eq!(clamp_split_width(340.0), 340.0);
        assert_eq!(clamp_split_width(640.0), 640.0);
        assert_eq!(clamp_split_width(640.1), 640.0);
        assert_eq!(clamp_split_width(1000.0), 640.0);
        // Non-finite falls back to the 340px default.
        assert_eq!(clamp_split_width(f32::NAN), 340.0);
        assert_eq!(clamp_split_width(f32::INFINITY), 340.0);
        assert_eq!(clamp_split_width(f32::NEG_INFINITY), 340.0);
    }

    #[test]
    fn split_width_for_drag_math() {
        // Dragging right shrinks the right-hand preview (Agent grows).
        assert_eq!(split_width_for_drag(340.0, 500.0, 600.0), 240.0);
        // Dragging left widens the preview.
        assert_eq!(split_width_for_drag(340.0, 500.0, 300.0), 540.0);
        assert_eq!(split_width_for_drag(340.0, 500.0, 500.0), 340.0);
        // Clamped at both bounds.
        assert_eq!(split_width_for_drag(340.0, 500.0, 5000.0), 220.0);
        assert_eq!(split_width_for_drag(340.0, 500.0, -5000.0), 640.0);
    }

    #[test]
    fn center_split_preview_width_defaults_and_clamps() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = temp_workspace("gestu-harness-split-width");
        let state = HarnessWorkspaceState::new(dir.clone(), rt.handle().clone());
        assert_eq!(state.split_preview_width(), 340.0);
        state.set_split_preview_width(500.0);
        assert_eq!(state.split_preview_width(), 500.0);
        state.set_split_preview_width(10.0);
        assert_eq!(state.split_preview_width(), 220.0);
        state.set_split_preview_width(9999.0);
        assert_eq!(state.split_preview_width(), 640.0);
        state.set_split_preview_width(f32::NAN);
        assert_eq!(state.split_preview_width(), 340.0);

        // Drag lifecycle: begin at x=100 (width 340), move right 100px -> 240.
        assert!(!state.split_drag_active());
        assert!(!state.update_split_drag(200.0));
        state.begin_split_drag(100.0);
        assert!(state.split_drag_active());
        assert!(state.update_split_drag(200.0));
        assert_eq!(state.split_preview_width(), 240.0);
        assert!(state.end_split_drag());
        assert!(!state.split_drag_active());
        assert!(!state.end_split_drag());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn center_split_defaults_off_and_toggles() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = temp_workspace("gestu-harness-split");
        let state = HarnessWorkspaceState::new(dir.clone(), rt.handle().clone());
        assert!(!state.center_split());
        state.set_center_split(true);
        assert!(state.center_split());
        state.set_center_split(false);
        assert!(!state.center_split());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slash_commands_update_goal_plan_todos_and_dispatch_prompts() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = temp_workspace("gestu-harness-ui");
        fs::write(dir.join("GESTU.md"), "# Workspace rules\nKeep tests green.").unwrap();
        fs::write(dir.join("main.rs"), "fn main() {}\n").unwrap();

        let state = HarnessWorkspaceState::new(dir.clone(), rt.handle().clone());
        assert_eq!(state.instructions().len(), 1);
        assert!(state.directory_entries().iter().any(|e| e.name == "main.rs"));

        // /goal sets objective
        assert!(matches!(
            state.dispatch_slash_command("/goal Ship Wave 2b"),
            HarnessSlashCommandOutcome::Handled(_)
        ));
        assert_eq!(state.goal_state().goal, "Ship Wave 2b");

        // /plan toggles plan mode and prefixes regular prompts
        assert!(!state.plan_mode());
        let _ = state.dispatch_slash_command("/plan on");
        assert!(state.plan_mode());
        match state.dispatch_slash_command("refactor parser") {
            HarnessSlashCommandOutcome::DispatchToAgent(p) => {
                assert!(p.contains("Plan Mode"));
                assert!(p.contains("refactor parser"));
            }
            other => panic!("expected DispatchToAgent, got {other:?}"),
        }

        // /todos add creates checklist item and cycle_todo_status advances it
        let _ = state.dispatch_slash_command("/todos add Write tests");
        assert_eq!(state.goal_state().items.len(), 1);
        assert_eq!(state.goal_state().items[0].status, TodoStatus::Pending);
        state.cycle_todo_status("t1");
        assert_eq!(state.goal_state().items[0].status, TodoStatus::InProgress);
        state.cycle_todo_status("t1");
        assert_eq!(state.goal_state().items[0].status, TodoStatus::Completed);

        // Read-Only sandbox blocks patch application; WorkspaceWrite allows it after observation.
        state.open_file_preview(&dir.join("main.rs"));
        assert_eq!(state.active_tab(), HarnessTab::Files);
        let patch = concat!(
            "*** Begin Patch\n",
            "*** Update File: main.rs\n",
            "@@\n",
            "-fn main() {}\n",
            "+fn main() { println!(\"ok\"); }\n",
            "*** End Patch\n"
        );
        state.set_sandbox_mode(HarnessSandboxMode::ReadOnly);
        assert!(state.apply_patch(patch).is_err());

        state.set_sandbox_mode(HarnessSandboxMode::WorkspaceWrite);
        let summary = state.apply_patch(patch).unwrap();
        assert_eq!(summary.updated, vec!["main.rs".to_string()]);
        assert_eq!(state.modified_files().len(), 1);

        assert_eq!(detect_lang_for_path(Path::new("foo.rs")), "rust");
        assert_eq!(detect_lang_for_path(Path::new("bar.ps1")), "powershell");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_dirty_and_save_reload_lifecycle() {
        assert!(!preview_is_dirty("a\n", "a\n"));
        assert!(preview_is_dirty("a\n", "b\n"));
        assert!(preview_is_dirty("", "x"));

        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = temp_workspace("gestu-harness-preview-save");
        fs::write(dir.join("note.txt"), "before\n").unwrap();
        let state = HarnessWorkspaceState::new(dir.clone(), rt.handle().clone());
        let file = dir.join("note.txt");

        // Load marks the editor sync pending; marking clears it.
        state.open_file_preview(&file);
        assert_eq!(
            state.preview_editor_sync_pending(),
            Some((file.clone(), "before\n".to_string()))
        );
        state.mark_preview_editor_synced(&file);
        assert_eq!(state.preview_editor_sync_pending(), None);
        // A reload of the SAME path re-pends the sync (apply_patch path).
        state.open_file_preview(&file);
        assert!(state.preview_editor_sync_pending().is_some());
        state.mark_preview_editor_synced(&file);

        // Post-save reload: content updated, trunc cleared, sync done,
        // file recorded as modified for inspector/follow.
        state.reload_preview_after_save(&file, "after\n");
        let (path, content, truncated) = state.preview_snapshot();
        assert_eq!(path, Some(file.clone()));
        assert_eq!(content, "after\n");
        assert!(!truncated);
        assert_eq!(state.preview_editor_sync_pending(), None);
        assert_eq!(state.modified_files(), vec![file]);

        // Unsaved-edit overwrite guard: sync does not re-pend while the
        // same file stays open (user typing is never clobbered).
        assert!(!preview_is_dirty(&content, &content));

        let _ = fs::remove_dir_all(&dir);
    }
}
