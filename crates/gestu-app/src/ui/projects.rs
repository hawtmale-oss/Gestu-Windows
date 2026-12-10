//! Projects screen (S3c): the first fleet UI. Pick a folder, Gestu makes a
//! safe copy per job (worktree, in `run_dispatch`), and every job lands here
//! as a task card. Open a card with a conversation and you are in Chat
//! (`AppController::select_conversation` also switches the route).
//!
//! UX law: icons + numbers over sentences. The only teaching sentences are
//! the empty-projects text below and each preset's own `layman_summary()`;
//! error lines are the backend's layman errors verbatim.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use chrono::{DateTime, Local};
use gestu_storage::models::{Project, SafetyPreset, WorkTask, WorkTaskStatus};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _,
    px,
};

use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, GestuSemantics, GestuSpacing};

/// Empty-state teaching sentence (the only one on this screen besides the
/// preset summaries). Locked by test — do not paraphrase.
pub const EMPTY_PROJECTS_TEXT: &str = "Projects are folders Gestu works in. Pick a folder to start \u{2014} Gestu makes a safe copy for each job, so your original stays untouched.";

/// Empty-tasks line, shown above the new-job form.
pub const EMPTY_TASKS_TEXT: &str = "No jobs yet \u{2014} describe one below.";

/// Prompt textarea placeholder.
pub const PROMPT_PLACEHOLDER: &str = "What would you like done?";

/// Browser toolbar toggle label (S4).
pub const BROWSER_TOGGLE_LABEL: &str = "Browser";

/// Address bar placeholder.
pub const BROWSER_ADDRESS_PLACEHOLDER: &str = "Type a web address";

/// Design Mode toggle labels (off / armed), one line each.
pub const DESIGN_MODE_OFF_LABEL: &str = "Select element";
pub const DESIGN_MODE_ON_LABEL: &str = "Selecting\u{2026}";

/// First-open browser hint (one-time per profile). Dismissal persists
/// via `AppSettings::dismiss_tip` under this id — deliberately NOT a
/// `tips.rs` entry: that file's priority list is this screen's tip bar,
/// and the browser hint belongs to the browser view itself.
pub const BROWSER_HINT_ID: &str = "tip.browser_first";
pub const BROWSER_HINT_TEXT: &str = "This is a mini web browser inside Gestu. Pages stay here. Press Esc in the page to come back to Gestu.";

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
    /// S4: address bar (Enter navigates; shell subscribes PressEnter).
    pub browser_address: Entity<InputState>,
}

impl ProjectsUiState {
    pub fn new(prompt: Entity<TextareaState>, browser_address: Entity<InputState>) -> Self {
        Self {
            selected_project_id: None,
            prompt,
            preset: SafetyPreset::default(),
            error: None,
            form_error: None,
            browser_open: false,
            browser_address,
        }
    }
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

/// Short local date (`YYYY-MM-DD`) for a task's `created_at`, following
/// the `DateTime::from_timestamp_millis` pattern used across the UI.
/// Empty string for non-positive stamps (caller omits the label).
pub fn short_date(epoch_ms: i64) -> String {
    if epoch_ms <= 0 {
        return String::new();
    }
    DateTime::from_timestamp_millis(epoch_ms)
        .map(|dt| {
            let local: DateTime<Local> = dt.into();
            local.format("%Y-%m-%d").to_string()
        })
        .unwrap_or_default()
}

pub fn render_projects(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
    cx_app: &App,
) -> AnyElement {
    let _ = cx_app;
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
        root = root.child(
            div()
                .w_full()
                .px(px(GestuSpacing::XL))
                .pt(px(GestuSpacing::MD))
                .child(
                    div()
                        .id("projects-needs-you")
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(sem.status_warn_container))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(sem.on_status_warn_container))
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
        return root.child(empty_projects(palette, state, callbacks)).into_any_element();
    }

    // Per-project task counts for the left-rail badges (snapshots are
    // cheap at this scale; tasks of the selected project are reused below).
    let selected_id = effective_selected_id(&projects, state.selected_project_id.as_deref());
    let mut tasks_by_project: Vec<(String, Vec<WorkTask>)> = Vec::new();
    for project in &projects {
        tasks_by_project.push((
            project.id.clone(),
            ctrl.project_tasks_snapshot(&project.id),
        ));
    }
    let task_count = |pid: &str| -> usize {
        tasks_by_project
            .iter()
            .find(|(id, _)| id == pid)
            .map(|(_, t)| t.len())
            .unwrap_or(0)
    };

    // Left column: fixed 260px rail.
    let mut left = div()
        .w(px(260.0))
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
                    .text_size(px(13.5))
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
                    .text_size(px(12.0))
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
        left = left.child(
            div()
                .px(px(GestuSpacing::MD))
                .py(px(GestuSpacing::SM))
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(err.clone()),
        );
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
                    .text_size(px(13.0))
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
                    .text_size(px(10.0))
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

        right = right.child(
            div()
                .w_full()
                .px(px(GestuSpacing::XL))
                .pt(px(GestuSpacing::LG))
                .pb(px(GestuSpacing::MD))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(project.name.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        // Display strip: rows stored before the
                        // storage-side normalize still carry `\\?\`.
                        .child(crate::state::strip_verbatim_prefix(&project.root_path)),
                ),
        );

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
        if tasks.is_empty() {
            task_list = task_list.child(
                div()
                    .text_size(px(12.5))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(EMPTY_TASKS_TEXT),
            );
        }
        for task in &tasks {
            task_list = task_list.child(task_card(ctrl, palette, task));
        }
        if state.browser_open {
            // S4: the Browser view replaces the task list AND the new-job
            // form (a Design Mode pick closes it again to reveal the
            // prompt it just filled — see shell's BrowserPick handler).
            if browser_hint_visible(ctrl) {
                right = right.child(browser_hint(ctrl, palette));
            }
            right = right.child(browser_view(ctrl, palette, state));
        } else {
            right = right.child(task_list);
            right = right.child(new_job_form(palette, state, callbacks));
        }
    }

    root.child(div().flex_1().min_h_0().w_full().flex().flex_row().child(left).child(right))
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
        .text_size(px(12.0))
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
                .text_size(px(12.5))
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
        .child(icon(icon_name, px(15.0), argb_to_hsla(palette.on_surface_variant)))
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
        .text_size(px(12.0))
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

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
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

fn task_card(ctrl: &Arc<AppController>, palette: &GestuPalette, task: &WorkTask) -> AnyElement {
    let sem = GestuSemantics::for_palette(palette);
    let (chip_bg, chip_fg) = match status_tone(task.status) {
        StatusTone::Muted => (palette.surface_container_high, palette.on_surface_variant),
        StatusTone::Info => (sem.status_info_container, sem.on_status_info_container),
        StatusTone::Warn => (sem.status_warn_container, sem.on_status_warn_container),
        StatusTone::Ok => (sem.status_ok_container, sem.on_status_ok_container),
        StatusTone::Error => (palette.error_container, palette.on_error_container),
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
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::MD));

    if let Some(cid) = conversation_id {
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

    card.child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(13.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(argb_to_hsla(palette.on_background))
            .child(task.title.clone()),
    )
    .when(!date.is_empty(), |el| {
        el.child(
            div()
                .flex_shrink_0()
                .font_family("JetBrains Mono")
                .text_size(px(11.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(date),
        )
    })
    .child(
        div()
            .id(SharedString::from(format!("project-task-status-{}", task.id)))
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(GestuRadius::PILL))
            .bg(argb_to_hsla(chip_bg))
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(argb_to_hsla(chip_fg))
            .child(AppController::dispatch_status_label(&task.status)),
    )
    .into_any_element()
}

fn new_job_form(
    palette: &GestuPalette,
    state: &ProjectsUiState,
    callbacks: &ProjectsCallbacks,
) -> AnyElement {
    let line = hairline(palette);
    let on_start = callbacks.on_start_job.clone();

    let mut chips = div().flex().flex_row().gap(px(GestuSpacing::SM));
    for preset in SafetyPreset::ALL.iter().copied() {
        let is_selected = preset == state.preset;
        let on_preset = callbacks.on_preset_change.clone();
        let mut chip = div()
            .id(SharedString::from(format!("project-preset-{}", preset.id())))
            .cursor_pointer()
            .px(px(12.0))
            .py(px(5.0))
            .rounded(px(GestuRadius::PILL))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .text_size(px(12.0))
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
                        .text_size(px(12.5))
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
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(state.preset.layman_summary()),
        )
        .when_some(state.form_error.clone(), |el, err| {
            el.child(
                div()
                    .text_size(px(11.5))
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
            created_at: updated_at,
            updated_at,
        }
    }

    #[test]
    fn empty_state_strings_are_exact() {
        assert_eq!(
            EMPTY_PROJECTS_TEXT,
            "Projects are folders Gestu works in. Pick a folder to start \u{2014} Gestu makes a safe copy for each job, so your original stays untouched."
        );
        assert_eq!(EMPTY_TASKS_TEXT, "No jobs yet \u{2014} describe one below.");
        assert_eq!(PROMPT_PLACEHOLDER, "What would you like done?");
    }

    #[test]
    fn browser_strings_are_exact() {
        assert_eq!(BROWSER_TOGGLE_LABEL, "Browser");
        assert_eq!(BROWSER_ADDRESS_PLACEHOLDER, "Type a web address");
        assert_eq!(DESIGN_MODE_OFF_LABEL, "Select element");
        assert_eq!(DESIGN_MODE_ON_LABEL, "Selecting\u{2026}");
        assert_eq!(BROWSER_HINT_ID, "tip.browser_first");
        assert_eq!(
            BROWSER_HINT_TEXT,
            "This is a mini web browser inside Gestu. Pages stay here. Press Esc in the page to come back to Gestu."
        );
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
        assert_eq!(SafetyPreset::default(), SafetyPreset::Standard);
    }

    #[test]
    fn needs_you_chip_text_is_bullet_count_label() {
        assert_eq!(needs_you_chip_text(1), "\u{25cf} 1 need your answer");
        assert_eq!(needs_you_chip_text(12), "\u{25cf} 12 need your answer");
    }

    #[test]
    fn effective_selection_falls_back_to_first_project() {
        let projects = vec![project("a"), project("b")];
        assert_eq!(effective_selected_id(&projects, Some("b")).as_deref(), Some("b"));
        assert_eq!(effective_selected_id(&projects, Some("gone")).as_deref(), Some("a"));
        assert_eq!(effective_selected_id(&projects, None).as_deref(), Some("a"));
        assert_eq!(effective_selected_id(&[], Some("a")), None);
        assert_eq!(effective_selected_id(&[], None), None);
    }

    #[test]
    fn status_tones_cover_every_status() {
        assert_eq!(status_tone(WorkTaskStatus::Queued), StatusTone::Muted);
        assert_eq!(status_tone(WorkTaskStatus::Running), StatusTone::Info);
        assert_eq!(status_tone(WorkTaskStatus::AwaitingReview), StatusTone::Warn);
        assert_eq!(status_tone(WorkTaskStatus::ChangesRequested), StatusTone::Warn);
        assert_eq!(status_tone(WorkTaskStatus::Done), StatusTone::Ok);
        assert_eq!(status_tone(WorkTaskStatus::Failed), StatusTone::Error);
        assert_eq!(status_tone(WorkTaskStatus::Cancelled), StatusTone::Muted);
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
        assert_eq!(title_from_prompt("\n  tidy   the  readme \n"), "tidy the readme");
        assert_eq!(title_from_prompt(""), "");
        let long = title_from_prompt(&"x".repeat(200));
        assert_eq!(long.chars().count(), 81);
        assert!(long.ends_with('\u{2026}'));
    }

    #[test]
    fn short_date_is_yyyy_mm_dd_or_empty() {
        // 2026-01-15T12:00:00Z in epoch ms; local date may shift by a day,
        // so assert the shape rather than TZ-dependent digits.
        let d = short_date(1_768_478_400_000);
        assert_eq!(d.len(), 10, "got {d:?}");
        assert_eq!(d.as_bytes()[4], b'-');
        assert_eq!(d.as_bytes()[7], b'-');
        assert!(d.starts_with("202"));
        assert_eq!(short_date(0), "");
        assert_eq!(short_date(-5), "");
    }
}
