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
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, StyledText, div, prelude::FluentBuilder as _, px,
};
use uuid::Uuid;

use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::markdown::{SyntaxTokenKind, highlight_code, render_markdown};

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

/// Thread-safe state backing the 3-pane Native Rust Gestu Harness workspace.
pub struct HarnessWorkspaceState {
    workspace_root: RwLock<PathBuf>,
    current_browse_dir: RwLock<PathBuf>,
    active_tab: RwLock<HarnessTab>,
    sandbox_mode: RwLock<HarnessSandboxMode>,
    plan_mode: RwLock<bool>,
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
        *self.active_tab.write().expect("tab") = HarnessTab::Files;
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
    on_exit: impl Fn(&mut App) + Clone + 'static,
    cx_app: &App,
) -> impl IntoElement {
    let line = hairline(palette);
    let workspace_root = state.workspace_root();
    let active_tab = state.active_tab();
    let sandbox = state.sandbox_mode();
    let plan_mode = state.plan_mode();
    let inspector_open = state.inspector_open();

    let prompt_has_text = !prompt_input.read(cx_app).value().trim().is_empty();
    let term_has_text = !terminal_input.read(cx_app).value().trim().is_empty();

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(palette.background))
        .text_color(argb_to_hsla(palette.on_background))
        // --- Top Bar ---
        .child(render_top_bar(
            state,
            palette,
            &workspace_root,
            sandbox,
            plan_mode,
            inspector_open,
            on_exit,
        ))
        // --- Main 3-Pane Body ---
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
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
    inspector_open: bool,
    on_exit: impl Fn(&mut App) + Clone + 'static,
) -> impl IntoElement {
    let line = hairline(palette);
    let st_open = state.clone();
    let st_plan = state.clone();
    let st_insp = state.clone();

    div()
        .w_full()
        .h(px(48.0))
        .px(px(14.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .border_b_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        // Left: Title + Workspace Path + Open Folder
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .min_w_0()
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(argb_to_hsla(palette.primary_container))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary_container))
                        .child("Gestu Harness"),
                )
                .child(
                    div()
                        .max_w(px(300.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_family("JetBrains Mono")
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(workspace_root.display().to_string()),
                )
                .child(
                    div()
                        .id("harness-open-folder")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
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
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .children(HarnessSandboxMode::ALL.iter().copied().map(|mode| {
                            let active = mode == sandbox;
                            let st_m = state.clone();
                            div()
                                .id(SharedString::from(format!("harness-sb-{mode:?}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .when(active, |el| {
                                    el.bg(argb_to_hsla(palette.primary_container))
                                        .text_color(argb_to_hsla(palette.on_primary_container))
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
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(8.0))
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
                        .child(if plan_mode { "Plan: ON" } else { "Plan Mode" }),
                )
                // Inspector toggle
                .child(
                    div()
                        .id("harness-inspector-toggle")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(line)
                        .bg(if inspector_open {
                            argb_to_hsla(palette.surface_container_high)
                        } else {
                            argb_to_hsla(palette.surface_container)
                        })
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, _, cx| {
                            st_insp.toggle_inspector();
                            cx.refresh_windows();
                        })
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
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .hover(|s| s.bg(argb_to_hsla(palette.error_container)))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, _, cx| {
                            on_exit(cx);
                        })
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
        .w(px(250.0))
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
                .py(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(line)
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("WORKSPACE FILES"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(4.0))
                        .when(can_go_up, |el| {
                            el.child(
                                div()
                                    .id("harness-dir-up")
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .text_size(px(11.0))
                                    .on_click(move |_, _, cx| {
                                        st_up.navigate_up();
                                        cx.refresh_windows();
                                    })
                                    .child(".."),
                            )
                        })
                        .child(
                            div()
                                .id("harness-dir-refresh")
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .text_size(px(11.0))
                                .on_click(move |_, _, cx| {
                                    st_ref.reload_workspace_metadata();
                                    cx.refresh_windows();
                                })
                                .child("↻"),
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
                .children(entries.into_iter().take(200).enumerate().map(|(i, entry)| {
                    let st_click = state.clone();
                    let p_click = entry.path.clone();
                    let p_reveal = entry.path.clone();
                    let is_dir = entry.is_dir;
                    let badge = if is_dir { "📁" } else { "📄" };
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
                        .py(px(4.0))
                        .rounded(px(6.0))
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
                                .gap(px(6.0))
                                .on_click(move |_, _, cx| {
                                    if is_dir {
                                        st_click.navigate_dir(p_click.clone());
                                    } else {
                                        st_click.open_file_preview(&p_click);
                                    }
                                    cx.refresh_windows();
                                })
                                .child(div().text_size(px(11.5)).child(badge))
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
                                    .text_size(px(10.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(size_label),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("harness-reveal-{i}")))
                                .cursor_pointer()
                                .px(px(4.0))
                                .rounded(px(4.0))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .text_size(px(10.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, _, _| {
                                    reveal_in_explorer(&p_reveal);
                                })
                                .child("↗"),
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
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.primary))
                                    .on_click(move |_, _, cx| {
                                        st_doc.open_file_preview(&doc_path);
                                        cx.refresh_windows();
                                    })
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
                                let sk_summary =
                                    format!("Skill **{}** (`/{}`): {}", sk.display_name, sk.id, sk.description);
                                div()
                                    .id(SharedString::from(format!("harness-skill-{i}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .on_click(move |_, _, cx| {
                                        st_sk.append_transcript(HarnessEntryRole::System, sk_summary.clone());
                                        st_sk.set_active_tab(HarnessTab::Agent);
                                        cx.refresh_windows();
                                    })
                                    .child(
                                        div()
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
    prompt_has_text: bool,
    term_has_text: bool,
) -> impl IntoElement {
    let tabs = [HarnessTab::Agent, HarnessTab::PowerShell, HarnessTab::Files];

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        // Tab bar
        .child(
            div()
                .w_full()
                .h(px(38.0))
                .px(px(12.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .border_b_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .children(tabs.into_iter().map(|tab| {
                    let is_active = tab == active_tab;
                    let st_tab = state.clone();
                    div()
                        .id(SharedString::from(format!("harness-tab-{tab:?}")))
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .when(is_active, |el| {
                            el.bg(argb_to_hsla(palette.primary_container))
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!is_active, |el| {
                            el.text_color(argb_to_hsla(palette.on_surface_variant))
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
                        })
                        .text_size(px(12.5))
                        .on_click(move |_, _, cx| {
                            st_tab.set_active_tab(tab);
                            cx.refresh_windows();
                        })
                        .child(tab.label())
                })),
        )
        // Active tab body
        .child(match active_tab {
            HarnessTab::Agent => {
                render_agent_tab(state, palette, line, prompt_input, prompt_has_text)
                    .into_any_element()
            }
            HarnessTab::PowerShell => {
                render_powershell_tab(state, palette, line, terminal_input, term_has_text)
                    .into_any_element()
            }
            HarnessTab::Files => render_file_preview_tab(state, palette, line).into_any_element(),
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
    ];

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
                    .py(px(8.0))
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
                            .child(
                                div()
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
                                        .text_size(px(11.5))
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
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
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
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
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
        // Scrollable Transcript
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .children(entries.into_iter().map(|entry| {
                    let (label, bg_col, border_col) = match entry.role {
                        HarnessEntryRole::User => (
                            "You",
                            argb_to_hsla(palette.surface_container_high),
                            argb_alpha(palette.primary, 0.25),
                        ),
                        HarnessEntryRole::Assistant => (
                            "Harness Agent",
                            argb_to_hsla(palette.surface_container_low),
                            line,
                        ),
                        HarnessEntryRole::System => (
                            "System",
                            argb_alpha(palette.surface_container, 0.7),
                            line,
                        ),
                    };
                    let prefix = format!("harness-md-{}", entry.id);
                    div()
                        .w_full()
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(border_col)
                        .bg(bg_col)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(label),
                        )
                        .child(render_markdown(&entry.content, palette, &prefix))
                })),
        )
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
                        .items_center()
                        .gap(px(6.0))
                        .children(quick_chips.iter().enumerate().map(|(i, (label, insert))| {
                            let pi_chip = prompt_input.clone();
                            let st_chip = state.clone();
                            let cmd_text = (*insert).to_string();
                            div()
                                .id(SharedString::from(format!("harness-chip-{i}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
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
                        .p(px(8.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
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
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(if prompt_has_text {
                                    argb_to_hsla(palette.primary)
                                } else {
                                    argb_to_hsla(palette.surface_container_high)
                                })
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
                                .child("Send"),
                        ),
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
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!("CWD: {}", cwd.display())),
                        )
                        .when(running, |e| {
                            e.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.primary))
                                    .child("Running..."),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!("Sandbox: {}", sandbox.label())),
                        )
                        .child(
                            div()
                                .id("harness-term-clear")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .text_size(px(11.5))
                                .on_click(move |_, _, cx| {
                                    st_clear.clear_terminal();
                                    cx.refresh_windows();
                                })
                                .child("Clear"),
                        ),
                ),
        )
        // Monospace terminal output
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(14.0))
                .bg(argb_to_hsla(palette.background))
                .font_family("JetBrains Mono")
                .text_size(px(12.0))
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
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .child(Input::new(terminal_input).appearance(false).bordered(false)),
                )
                .child(
                    div()
                        .id("harness-term-run")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(if term_has_text {
                            argb_to_hsla(palette.primary)
                        } else {
                            argb_to_hsla(palette.surface_container_high)
                        })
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
                        .child("Run"),
                ),
        )
}

fn render_file_preview_tab(
    state: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
) -> impl IntoElement {
    let (preview_path, content, truncated) = state.preview_snapshot();

    let Some(path) = preview_path else {
        return div()
            .flex_1()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .text_color(argb_to_hsla(palette.on_surface_variant))
            .child("Select a file from the workspace explorer to preview it here.")
            .into_any_element();
    };

    let lang = detect_lang_for_path(&path);
    let path_str = path.display().to_string();
    let copy_path = path_str.clone();
    let reveal_path = path.clone();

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
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(argb_to_hsla(palette.surface_container_high))
                                    .text_size(px(10.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(lang),
                            )
                        })
                        .when(truncated, |el| {
                            el.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(argb_to_hsla(palette.error))
                                    .child("(truncated at 256 KB)"),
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
                                .id("harness-copy-path")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .text_size(px(11.5))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_path.clone(),
                                    ));
                                })
                                .child("Copy Path"),
                        )
                        .child(
                            div()
                                .id("harness-preview-reveal")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .text_size(px(11.5))
                                .on_click(move |_, _, _| {
                                    reveal_in_explorer(&reveal_path);
                                })
                                .child("Reveal in Explorer"),
                        ),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(16.0))
                .bg(argb_to_hsla(palette.background))
                .font_family("JetBrains Mono")
                .text_size(px(12.5))
                .child(render_highlighted_preview(&content, lang, palette)),
        )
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

    div()
        .w(px(280.0))
        .h_full()
        .flex_shrink_0()
        .border_l_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        .overflow_y_scrollbar()
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(14.0))
        // Goal & Todo Checklist
        .child(
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("GOAL & TODOS"),
                        )
                        .when(total > 0, |e| {
                            e.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.primary))
                                    .child(format!("{done}/{total}")),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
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
                    let marker = match item.status {
                        TodoStatus::Completed => "✓",
                        TodoStatus::InProgress => "◐",
                        TodoStatus::Blocked => "!",
                        TodoStatus::Pending => "○",
                    };
                    div()
                        .id(SharedString::from(format!("harness-todo-{}", item.id)))
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .on_click(move |_, _, cx| {
                            st_item.cycle_todo_status(&id_click);
                            cx.refresh_windows();
                        })
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.primary))
                                .child(marker),
                        )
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
        // Background Jobs
        .child(
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(format!("BACKGROUND JOBS ({})", jobs.len())),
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
                        .p(px(8.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container_low))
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
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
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
        // Observed / Modified Files
        .child(
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(format!(
                            "FILES ({} read · {} edited)",
                            observed.len(),
                            modified.len()
                        )),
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
                        .text_size(px(11.5))
                        .font_family("JetBrains Mono")
                        .text_color(argb_to_hsla(palette.primary))
                        .on_click(move |_, _, cx| {
                            st_p.open_file_preview(&p);
                            cx.refresh_windows();
                        })
                        .child(format!("M  {label}"))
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
                        .text_size(px(11.5))
                        .font_family("JetBrains Mono")
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .on_click(move |_, _, cx| {
                            st_p.open_file_preview(&p);
                            cx.refresh_windows();
                        })
                        .child(format!("R  {label}"))
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
