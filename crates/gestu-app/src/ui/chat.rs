use crate::turn_runtime::{read_recover, write_recover};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Local, Timelike as _};
use gestu_llm::pricing::{estimate_cost_usd, format_cost_usd};
use gestu_storage::DailyFocusStore;
use gestu_storage::models::{ChatMessage, ChatRole, CreatedFile, ThemeMode};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    ClipboardItem, Entity, Focusable as _, FontWeight, ImageSource, InteractiveElement,
    IntoElement, MouseButton, ObjectFit, ParentElement, Pixels, Point, SharedString,
    StatefulInteractiveElement, Styled, StyledImage as _, Window, div, img, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px,
};

use crate::icons::icon;
use crate::state::{AppController, AppRoute, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::composer::ComposerMenu;
use crate::ui::dynamic_ui::DynamicUiContext;
use crate::ui::file_paths::extract_context_dirs_from_conversation;
use crate::ui::markdown::{
    MarkdownRenderOptions, render_markdown_with_options, render_selectable_text,
};
use crate::ui::selectable_text::FileContextMenuCallback;
use crate::ui::tokens::{
    GestuRadius, GestuSemantics, GestuSpacing, GestuStroke, GestuTypeScale, bar_hairline,
};

pub type StartEditFn = Arc<dyn Fn(usize, String, &mut Window, &mut gpui_kit::App) + 'static>;
pub type OpenImagePreviewFn =
    Arc<dyn Fn(String, Arc<gpui_kit::Image>, &mut gpui_kit::App) + 'static>;
pub type OpenChatContextMenuFn = Arc<
    dyn Fn(Point<Pixels>, usize, String, ChatRole, String, bool, &mut Window, &mut gpui_kit::App)
        + 'static,
>;

/// The expanded-reasoning key for the reply that is still streaming.
const LIVE_REASONING_KEY: &str = "__live_reasoning__";

/// Default number of newest messages rendered in the chat transcript so multi-thousand-message
/// threads stay instantaneous (older messages remain 1 click away via "Show earlier").
pub const DEFAULT_TRANSCRIPT_WINDOW: usize = 60;

pub struct ChatCallbacks {
    pub on_toggle_reasoning: Arc<dyn Fn(String) + 'static>,
    pub on_start_edit: StartEditFn,
    pub on_commit_edit: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_cancel_edit: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_open_image_preview: OpenImagePreviewFn,
    pub on_open_context_menu: OpenChatContextMenuFn,
    pub on_open_file_context_menu: FileContextMenuCallback,
    /// The transcript's scroll position, kept across frames so the view can follow a reply.
    pub transcript_scroll: gpui_kit::ScrollHandle,
    /// `(conversation id, message count)` at the last frame, to jump down on send or switch.
    pub scroll_memo: std::rc::Rc<std::cell::RefCell<(String, usize, bool)>>,
    /// Whether the transcript follows the newest text (the follow-lock).
    pub follow_lock: std::rc::Rc<std::cell::Cell<bool>>,
    /// Maximum tail messages currently rendered in this conversation (starts at 60; expands on click).
    pub transcript_window: std::rc::Rc<std::cell::Cell<usize>>,
    /// S54: shared plan-approval editor (title/steps entities + editing id).
    pub plan_editor: crate::ui::approvals::PlanEditorInputs,
}

struct PendingAttachmentView {
    index: usize,
    label: String,
    uri: Option<String>,
    image: Option<Arc<gpui_kit::Image>>,
}

/// S9f: `@`-mention helpers for the composer (Zed pattern). The last
/// whitespace-delimited token, when it starts with `@` and has a
/// query after it, offers workspace files; picking one rewrites
/// that token to `@<path> ` in place.
static MENTION_CACHE: std::sync::Mutex<Option<(std::path::PathBuf, Vec<String>)>> =
    std::sync::Mutex::new(None);

pub fn mention_query(draft: &str) -> Option<(usize, String)> {
    let start = draft
        .rfind(|c: char| c.is_whitespace())
        .map(|i| i + 1)
        .unwrap_or(0);
    let query = draft[start..].strip_prefix('@')?;
    if query.is_empty() || query.contains('\n') {
        return None;
    }
    Some((start, query.to_string()))
}

pub fn apply_mention(draft: &str, token_start: usize, path: &str) -> String {
    let mut out = draft[..token_start].to_string();
    out.push('@');
    out.push_str(path);
    out.push(' ');
    out
}

/// S9f: split dropped paths — existing directories become `@mentions`
/// (the agent explores them), everything else attaches as a file.
pub fn partition_dropped_paths(
    paths: &[std::path::PathBuf],
) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    let mut attach = Vec::new();
    let mut mention = Vec::new();
    for p in paths {
        if p.is_dir() {
            mention.push(p.clone());
        } else {
            attach.push(p.clone());
        }
    }
    (attach, mention)
}

pub fn filter_mentions(files: &[String], query: &str, cap: usize) -> Vec<String> {
    let q = query.to_ascii_lowercase();
    files
        .iter()
        .filter(|f| f.to_ascii_lowercase().contains(&q))
        .take(cap)
        .cloned()
        .collect()
}

fn mention_files(root: &std::path::Path) -> Vec<String> {
    let mut guard = MENTION_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((cached_root, files)) = &*guard {
        if cached_root == root {
            return files.clone();
        }
    }
    let files = crate::ui::palette::walk_project_files(root, 2000);
    *guard = Some((root.to_path_buf(), files.clone()));
    files
}

#[cfg(test)]
mod mention_tests {
    use super::*;

    #[test]
    fn mention_query_detects_trailing_at_token() {
        assert_eq!(mention_query("fix @log"), Some((4, "log".into())));
        assert_eq!(mention_query("@src/ma"), Some((0, "src/ma".into())));
        assert_eq!(mention_query("hello @"), None);
        assert_eq!(mention_query("hello "), None);
        assert_eq!(mention_query("email a@b.com"), None);
        assert_eq!(mention_query("no mention"), None);
        assert_eq!(mention_query("line1\n@fil"), Some((6, "fil".into())));
    }

    #[test]
    fn apply_mention_rewrites_only_the_token() {
        assert_eq!(
            apply_mention("fix @log", 4, "src/logger.rs"),
            "fix @src/logger.rs "
        );
        assert_eq!(apply_mention("@x", 0, "a/b.rs"), "@a/b.rs ");
    }

    #[test]
    fn partition_dropped_paths_splits_dirs_from_files() {
        let dir = std::env::temp_dir();
        let file = dir.join("gestu-drop-probe.txt");
        std::fs::write(&file, "x").unwrap();
        let (attach, mention) =
            partition_dropped_paths(&[dir.clone(), file.clone(), dir.join("missing-xyz")]);
        assert_eq!(mention, vec![dir.clone()]);
        assert_eq!(attach.len(), 2);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn plan_steps_format_numbered_and_capped() {
        assert_eq!(
            format_plan_steps(&["  do   a ".into(), "then b".into()]),
            "1. do a\n2. then b"
        );
        let many: Vec<String> = (0..10).map(|i| format!("s{i}")).collect();
        let out = format_plan_steps(&many);
        assert_eq!(out.lines().count(), 9);
        assert!(out.ends_with('…'));
        assert_eq!(format_plan_steps(&[]), "");
    }

    #[test]
    fn approval_depth_suffix_table() {
        assert_eq!(approval_depth_suffix(0), "");
        assert_eq!(approval_depth_suffix(1), "");
        assert_eq!(approval_depth_suffix(2), " (+1 more waiting)");
        assert_eq!(approval_depth_suffix(5), " (+4 more waiting)");
    }

    #[test]
    fn filter_mentions_case_insensitive_and_capped() {
        let files = vec![
            "src/Main.rs".to_string(),
            "docs/readme.md".into(),
            "src/util.rs".into(),
        ];
        assert_eq!(filter_mentions(&files, "MAIN", 6), vec!["src/Main.rs"]);
        assert_eq!(filter_mentions(&files, "src/", 2).len(), 2);
        assert!(filter_mentions(&files, "zzz", 6).is_empty());
    }
}

pub(crate) fn compact_nav(width: f32, height: f32) -> bool {
    width < 600. || height < 480.
}

#[allow(clippy::too_many_arguments)]
pub fn render_chat(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    composer: &Entity<TextareaState>,
    expanded_reasoning: &HashSet<String>,
    editing_message: Option<&(usize, Entity<InputState>)>,
    dynamic_ui_inputs: &Arc<Mutex<HashMap<String, Entity<InputState>>>>,
    reply_review: &mut crate::ui::follow_up::Review,
    callbacks: &ChatCallbacks,
    workspace_width: f32,
    window: &mut Window,
    cx_app: &mut gpui_kit::App,
) -> impl IntoElement {
    let messages = Arc::clone(&*read_recover(&ctrl.chat_messages));
    let total_privacy = ctrl.settings.total_privacy_mode();
    let full_access = ctrl.settings.is_full_access_mode();
    let memory_writes_enabled = ctrl.settings.is_memory_writes_enabled();
    let memory_master_enabled = ctrl.settings.is_memory_enabled();
    let dry_run = ctrl.settings.dry_run_mode();
    let show_thinking = ctrl.settings.show_thinking_in_chat();
    let live_reasoning_open = expanded_reasoning.contains(LIVE_REASONING_KEY);
    let show_tool_runs = ctrl.settings.show_tool_runs_in_chat();
    let show_stats = ctrl.settings.show_response_stats_in_chat();
    let speaking_id = read_recover(&ctrl.is_speaking_msg_id).clone();
    let is_dictating = ctrl.is_dictating.load(Ordering::SeqCst);
    let voice_on = ctrl.voice_mode();
    let voice_phase = ctrl.voice_phase();
    let today_drawer_open = ctrl.today_drawer_open.load(Ordering::SeqCst);
    let win_width_px = f32::from(window.bounds().size.width) - workspace_width;
    let height = f32::from(window.bounds().size.height);
    let compact_nav = workspace_width > 0. || compact_nav(win_width_px, height);
    let sidebar_w_px = if compact_nav {
        0.
    } else if ctrl.sidebar_collapsed.load(Ordering::SeqCst) {
        52.
    } else {
        264.
    };
    let agents_visible = workspace_width == 0. && super::agents::visible(ctrl, win_width_px);
    let drawer = if agents_visible && super::agents::docked(win_width_px) {
        super::agents::WIDTH
    } else if today_drawer_open && win_width_px >= 1180. {
        360.
    } else {
        0.
    };
    let content_width_px = (win_width_px - sidebar_w_px - drawer).max(200.0);
    let small = content_width_px < 470. || height < 480.;
    let resp = ChatResponsiveLayout::for_width(content_width_px);
    let open_focus_count = DailyFocusStore::new(ctrl.settings.clone())
        .open_items()
        .len();
    let dictation_partial = if is_dictating {
        read_recover(&ctrl.dictation_partial).clone()
    } else {
        String::new()
    };

    // Voice card pulse is driven by a low-CPU ~8 FPS timer in shell.rs (only while
    // actively listening/speaking) instead of an unbounded 60-144 FPS animation loop.

    // `/command` and `/skill` autocomplete suggestions when composer starts with `/`
    let composer_draft = composer.read(cx_app).value().to_string();
    let composer_focused = composer
        .read(cx_app)
        .focus_handle(cx_app)
        .is_focused(window);
    const CHAT_SLASH_COMMANDS: &[(&str, &str, &str, &str)] = &[
        (
            "chrome",
            "Chrome Debug Mode",
            "Attach/launch Google Chrome CDP (/chrome [url])",
            "/chrome ",
        ),
        (
            "browser",
            "Built-in Browser",
            "Open Gestu's persistent WebView2 browser (/browser [url])",
            "/browser ",
        ),
        (
            "context",
            "Context Budget",
            "Show active model, context usage, workspace & rules",
            "/context",
        ),
        (
            "diff",
            "Git Diff",
            "Show uncommitted git diff in the active workspace",
            "/diff",
        ),
        (
            "review",
            "Code Review",
            "Review uncommitted workspace changes for bugs & security",
            "/review",
        ),
        (
            "compact",
            "Compact Context",
            "Summarize older turns to reclaim context window",
            "/compact",
        ),
        (
            "rewind",
            "Rewind Files",
            "Undo workspace file edits from the last agent turn",
            "/rewind",
        ),
        (
            "todos",
            "Task Checklist",
            "Show active multi-step agent checklist progress",
            "/todos",
        ),
        (
            "agents",
            "Subagents",
            "List active and persisted parallel subagents",
            "/agents",
        ),
        (
            "sandbox",
            "Shell Sandbox",
            "Inspect or switch Windows kernel shell sandbox mode",
            "/sandbox",
        ),
        (
            "init",
            "Init AGENTS.md",
            "Inspect workspace and draft GESTU.md / AGENTS.md",
            "/init",
        ),
        (
            "clear",
            "New Thread",
            "Start a fresh conversation thread",
            "/clear",
        ),
    ];
    let skill_matches: Vec<(String, String, String, String)> = if let Some(rest) =
        composer_draft.strip_prefix('/')
        && !rest.contains('\n')
        && !rest.contains(' ')
    {
        let q = rest.to_ascii_lowercase();
        let mut items: Vec<(String, String, String, String)> = CHAT_SLASH_COMMANDS
            .iter()
            .filter(|(cmd, name, desc, _)| {
                q.is_empty()
                    || cmd.contains(&q)
                    || name.to_ascii_lowercase().contains(&q)
                    || desc.to_ascii_lowercase().contains(&q)
            })
            .map(|(cmd, name, desc, ins)| {
                (
                    cmd.to_string(),
                    name.to_string(),
                    desc.to_string(),
                    ins.to_string(),
                )
            })
            .collect();
        for s in ctrl.skills.list_skills() {
            if s.enabled
                && (q.is_empty()
                    || s.id.to_ascii_lowercase().contains(&q)
                    || s.display_name.to_ascii_lowercase().contains(&q))
            {
                let ins = format!("Use the `{}` skill: ", s.id);
                items.push((s.id, s.display_name, s.description, ins));
            }
        }
        items.truncate(8);
        items
    } else {
        Vec::new()
    };

    // `@`-file mentions (S9f): suggestions for the trailing @token.
    let mention_matches: Vec<(usize, String)> = match mention_query(&composer_draft) {
        Some((start, query)) if composer_focused => {
            let root = ctrl.harness.workspace_root();
            filter_mentions(&mention_files(&root), &query, 6)
                .into_iter()
                .map(|p| (start, p))
                .collect()
        }
        _ => Vec::new(),
    };

    let pending_views: Vec<PendingAttachmentView> = read_recover(&ctrl.pending_attachments)
        .iter()
        .enumerate()
        .map(|(i, att)| PendingAttachmentView {
            index: i,
            label: att
                .file_name
                .clone()
                .unwrap_or_else(|| att.mime_type.clone()),
            uri: att.uri.clone(),
            image: ctrl.gpui_image_for_attachment(att),
        })
        .collect();
    let pending_attachment_count = pending_views.len();
    let is_streaming = ctrl.is_streaming.load(Ordering::SeqCst);
    let inbox = ctrl.active_runtime().steering_queue.clone();
    let queued_steering = if is_streaming {
        inbox.entries()
    } else {
        Vec::new()
    };
    let pending_steer_count = queued_steering.len();
    let live_exchanges = if is_streaming {
        inbox.preview()
    } else {
        Vec::new()
    };
    let comp_chip = composer.clone();
    let stream_elapsed = ctrl.stream_elapsed_secs();
    let (stream_text, stream_reasoning, stream_status) = if is_streaming {
        (
            ctrl.stream_text.read_recover().clone(),
            ctrl.stream_reasoning.read_recover().clone(),
            ctrl.stream_status.read_recover().clone(),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    let last_telemetry = read_recover(&ctrl.last_telemetry).clone();

    let action_req = ctrl.gates.action.current_pending();
    let root_req = ctrl.gates.root.current_pending();
    let mem_req = ctrl.gates.memory.current_pending();
    let plan_req = ctrl.gates.plan.current_pending();
    let soul_req = ctrl.gates.soul.current_pending();

    let ctrl_theme = ctrl.clone();
    let ctrl_full_access = ctrl.clone();
    let ctrl_dry_run = ctrl.clone();
    let ctrl_today_top = ctrl.clone();
    let ctrl_attach = ctrl.clone();
    let ctrl_mic = ctrl.clone();
    let ctrl_send = ctrl.clone();
    let ctrl_steer = ctrl.clone();
    let ctrl_stop = ctrl.clone();
    let ctrl_stop_voice = ctrl.clone();
    let ctrl_dui = ctrl.clone();
    let comp_for_send = composer.clone();
    let comp_for_clear = composer.clone();
    let comp_for_steer = composer.clone();
    let comp_for_steer_clear = composer.clone();
    let line = hairline(palette);
    let sem = GestuSemantics::for_palette(palette);

    let on_dui_callback: crate::ui::dynamic_ui::UiCallbackFn = Arc::new(move |event, fields| {
        ctrl_dui.submit_ui_callback(event, fields);
    });

    let mut dui_ctx = DynamicUiContext {
        store: ctrl.dynamic_ui_store.clone(),
        inputs: dynamic_ui_inputs.clone(),
        on_callback: on_dui_callback,
        window,
        cx: cx_app,
    };

    let last_assistant_idx = messages
        .iter()
        .rposition(|m| m.role == ChatRole::Assistant && !m.status_note);

    // Follow-lock scroll management & conversation-switch window reset.
    let transcript_scroll = callbacks.transcript_scroll.clone();
    let follow_lock = callbacks.follow_lock.clone();
    let transcript_window = callbacks.transcript_window.clone();
    let near_bottom = {
        let off = transcript_scroll.offset();
        let max = transcript_scroll.max_offset();
        max.y <= px(1.0) || (-off.y) >= max.y - px(72.0)
    };
    {
        let conv_id = read_recover(&ctrl.current_conversation_id).clone();
        let mut memo = callbacks.scroll_memo.borrow_mut();
        let switched = memo.0 != conv_id;
        let grew = messages.len() > memo.1;
        let user_sent = grew && messages.last().is_some_and(|m| m.role == ChatRole::User);
        if switched {
            transcript_window.set(DEFAULT_TRANSCRIPT_WINDOW);
            follow_lock.set(true);
            transcript_scroll.scroll_to_bottom();
        } else if user_sent {
            follow_lock.set(true);
            transcript_scroll.scroll_to_bottom();
        } else if follow_lock.get() {
            // Scroll down BEFORE testing `!near_bottom` when new messages/stream chunks arrive,
            // otherwise the newly increased `max.y` falsely unlocks follow_lock right as an answer lands!
            if is_streaming || grew {
                transcript_scroll.scroll_to_bottom();
            } else if !near_bottom && memo.2 {
                follow_lock.set(false);
            }
        } else if grew && near_bottom {
            follow_lock.set(true);
            transcript_scroll.scroll_to_bottom();
        }
        *memo = (conv_id, messages.len(), near_bottom || is_streaming || grew);
    }

    // Window very long threads (e.g. 2,500+ messages) to the newest N entries so GPUI layout &
    // window dragging stay silky smooth; older messages stay one click away at the top.
    let visible_limit = transcript_window.get().max(DEFAULT_TRANSCRIPT_WINDOW);
    let mut start_idx = messages.len().saturating_sub(visible_limit);
    while start_idx > 0 && messages[start_idx].role == ChatRole::Tool {
        start_idx -= 1;
    }
    let hidden_older_count = start_idx;

    // Group consecutive ChatRole::Tool messages into a single sleek collapsible ToolsRibbon per turn.
    let mut rendered_messages: Vec<gpui_kit::AnyElement> =
        Vec::with_capacity(messages.len().saturating_sub(start_idx) + 1);
    if hidden_older_count > 0 {
        let win_more = transcript_window.clone();
        let win_all = transcript_window.clone();
        let total_len = messages.len();
        rendered_messages.push(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .py(px(6.0))
                .child(
                    div()
                        .id("transcript-load-earlier")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(argb_to_hsla(palette.outline_variant))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .on_click(move |_, _, cx| {
                            win_more.set(win_more.get().saturating_add(100));
                            cx.refresh_windows();
                        })
                        .child(format!(
                            "Show 100 earlier ({hidden_older_count} older messages hidden)"
                        )),
                )
                .child(
                    div()
                        .id("transcript-show-all")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container_low))
                        .border_1()
                        .border_color(argb_to_hsla(palette.outline_variant))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .on_click(move |_, _, cx| {
                            win_all.set(total_len.max(DEFAULT_TRANSCRIPT_WINDOW));
                            cx.refresh_windows();
                        })
                        .child("Show all"),
                )
                .into_any_element(),
        );
    }
    let workspace_root_for_paths = ctrl.harness.workspace_root();
    let conv_base_dirs =
        extract_context_dirs_from_conversation(&messages, Some(&workspace_root_for_paths));
    let mut doc_order: u64 = 1;
    let mut i = start_idx;
    while i < messages.len() {
        if is_agent_work_message(&messages[i]) {
            let start = i;
            while i < messages.len() && is_agent_work_message(&messages[i]) {
                i += 1;
            }
            let slice = &messages[start..i];
            let ribbon_key = format!("__tools_ribbon_{}", slice[0].id);
            let is_open = expanded_reasoning.contains(&ribbon_key);
            if let Some(el) = render_agent_steps_ribbon(
                slice,
                ribbon_key,
                is_open,
                show_tool_runs,
                show_thinking,
                palette,
                &conv_base_dirs,
                &mut doc_order,
                callbacks.on_toggle_reasoning.clone(),
                callbacks.on_open_file_context_menu.clone(),
            ) {
                rendered_messages.push(el);
            }
            continue;
        }
        let idx = i;
        let msg = &messages[idx];
        let extra_tel = if Some(idx) == last_assistant_idx {
            last_telemetry.as_ref()
        } else {
            None
        };
        rendered_messages.push(render_message_bubble(
            ctrl,
            idx,
            msg,
            palette,
            content_width_px < 500.,
            expanded_reasoning.contains(&msg.id),
            show_thinking,
            show_stats,
            speaking_id.as_deref() == Some(msg.id.as_str()),
            extra_tel,
            editing_message,
            &conv_base_dirs,
            &mut doc_order,
            callbacks,
            &mut dui_ctx,
        ));
        i += 1;
    }

    let live_reasoning_doc_order = doc_order;
    doc_order = doc_order.saturating_add(1);
    let live_tools_base_doc_order = doc_order;
    doc_order = doc_order.saturating_add(32);
    let live_voice_doc_order = doc_order;
    doc_order = doc_order.saturating_add(1);

    let rendered_stream_markdown = if is_streaming && !stream_text.is_empty() {
        let stream_opts = MarkdownRenderOptions {
            base_dirs: conv_base_dirs.clone(),
            on_file_context_menu: Some(callbacks.on_open_file_context_menu.clone()),
            doc_order_start: doc_order,
        };
        let (el, next_order) = render_markdown_with_options(
            &stream_text,
            palette,
            "streaming",
            Some(&mut dui_ctx),
            &stream_opts,
        );
        doc_order = next_order;
        Some(el.into_any_element())
    } else {
        None
    };
    let _ = doc_order;
    let live_voice_caption = read_recover(&ctrl.voice_live_status).clone();
    let active_tools = ctrl.active_runtime().active_tools_snapshot();
    let active_subagents = if agents_visible && !super::work::enabled(ctrl) {
        Vec::new()
    } else {
        let chat_id = read_recover(&ctrl.current_conversation_id).clone();
        gestu_tools::subagent::SubagentManager::global()
            .active_running()
            .into_iter()
            .filter(|r| r.parent_conversation_id.as_deref() == Some(chat_id.as_str()))
            .collect()
    };
    let locked = follow_lock.get();
    let show_jump = !near_bottom && !messages.is_empty();
    let show_following_pill = is_streaming && locked && near_bottom && !messages.is_empty();
    let jump_scroll = transcript_scroll.clone();
    let jump_lock = follow_lock.clone();
    let follow_pause_lock = follow_lock.clone();

    let has_draft = !composer_draft.trim().is_empty() || pending_attachment_count > 0;
    let composer_border = if composer_focused || has_draft {
        argb_alpha(palette.primary, 0.34)
    } else {
        argb_to_hsla(palette.outline_variant)
    };

    let composer_block = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        // S9f: dropped files attach; dropped folders insert @mentions.
        .on_drop({
            let ctrl_drop = ctrl.clone();
            let comp_drop = comp_for_send.clone();
            move |paths: &gpui_kit::ExternalPaths, window, cx| {
                let (attach, mention) = partition_dropped_paths(&paths.0);
                for p in &attach {
                    let _ = ctrl_drop.add_attachment_from_path(p);
                }
                if !mention.is_empty() {
                    let insert: String = mention
                        .iter()
                        .map(|p| format!("@{} ", p.display()))
                        .collect();
                    comp_drop.update(cx, |st, cx_in| {
                        let cur = st.value().to_string();
                        let next = format!("{cur}{insert}");
                        st.set_value(&next, window, cx_in);
                    });
                }
                cx.refresh_windows();
            }
        })
        // S9b: queued steering chips — click loads back into the composer
        // for editing, × discards. No labels; the chips are the messages.
        .when(!queued_steering.is_empty(), |el| {
            let mut row = el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .pb(px(8.0)),
            );
            for &(i, ref msg) in &queued_steering {
                let label: String = msg.chars().take(40).collect();
                let label = if msg.chars().count() > 40 {
                    format!("{label}…")
                } else {
                    label
                };
                let edit = inbox.clone();
                let discard = inbox.clone();
                let send = inbox.clone();
                let comp_i = comp_chip.clone();
                let full = msg.clone();
                row = row.child(
                    div()
                        .id(format!("steer-chip-{i}"))
                        .cursor_pointer()
                        .rounded(px(GestuRadius::PILL))
                        .border_1()
                        .border_color(argb_alpha(palette.secondary, 0.45))
                        .bg(argb_to_hsla(palette.secondary_container))
                        .px(px(10.0))
                        .py(px(4.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .hover(|s| s.opacity(0.92))
                        .on_click(move |_, window, cx| {
                            if edit.remove_id(i).is_some() {
                                comp_i.update(cx, |st, cx_in| {
                                    st.set_value(&full, window, cx_in);
                                });
                                comp_i.read(cx).focus_handle(cx).focus(window, cx);
                            }
                            cx.refresh_windows();
                        })
                        .child(
                            div()
                                .text_size(px(crate::ui::tokens::GestuTypeScale::SMALL))
                                .text_color(argb_to_hsla(palette.on_secondary_container))
                                .truncate()
                                .min_w_0()
                                .child(label),
                        )
                        .max_w_full()
                        .child(
                            div()
                                .id(format!("steer-now-{i}"))
                                .cursor_pointer()
                                .flex_shrink_0()
                                .rounded(px(9.))
                                .px(px(8.))
                                .py(px(3.))
                                .bg(argb_to_hsla(palette.primary))
                                .text_color(argb_to_hsla(palette.on_primary))
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .hover(|h| h.opacity(0.85))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    send.send_now(i);
                                    cx.refresh_windows();
                                })
                                .child("Send now"),
                        )
                        .child(
                            div()
                                .id(format!("steer-chip-x-{i}"))
                                .cursor_pointer()
                                .px(px(2.0))
                                .text_size(px(crate::ui::tokens::GestuTypeScale::SMALL))
                                .text_color(argb_to_hsla(palette.on_secondary_container))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = discard.remove_id(i);
                                    cx.refresh_windows();
                                })
                                .child("×"),
                        ),
                );
            }
            row
        })
        // Reserve the full control height outside the message viewport.
        .when(show_jump || show_following_pill, |el| {
            el.child(
                div().relative().w_full().h(px(40.0)).flex_shrink_0().child(
                    div()
                        .absolute()
                        .bottom(px(4.0))
                        .right(px(12.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .when(show_jump, |row| {
                            row.child(
                                div()
                                    .id("jump-to-latest")
                                    .cursor_pointer()
                                    .h(px(32.0))
                                    .px(px(13.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .border_1()
                                    .border_color(argb_alpha(palette.secondary, 0.45))
                                    .bg(argb_to_hsla(palette.secondary_container))
                                    .shadow_md()
                                    .hover(|s| s.opacity(0.92))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_click(move |_, _, cx| {
                                        jump_lock.set(true);
                                        jump_scroll.scroll_to_bottom();
                                        cx.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::ArrowDown,
                                        px(14.0),
                                        argb_to_hsla(palette.on_secondary_container),
                                    ))
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(
                                                palette.on_secondary_container,
                                            ))
                                            .child(if is_streaming {
                                                "Follow reply"
                                            } else {
                                                "Jump to latest"
                                            }),
                                    ),
                            )
                        })
                        .when(show_following_pill, |row| {
                            row.child(
                                div()
                                    .id("follow-lock")
                                    .cursor_pointer()
                                    .h(px(28.0))
                                    .px(px(11.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .border_1()
                                    .border_color(argb_alpha(palette.primary, 0.35))
                                    .bg(argb_to_hsla(palette.surface_container_high))
                                    .shadow_sm()
                                    .hover(|s| {
                                        s.bg(argb_to_hsla(palette.surface_container_highest))
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_click(move |_, _, cx| {
                                        follow_pause_lock.set(false);
                                        cx.refresh_windows();
                                    })
                                    .child(
                                        div()
                                            .w(px(6.5))
                                            .h(px(6.5))
                                            .rounded(px(GestuRadius::PILL))
                                            .bg(argb_to_hsla(palette.primary)),
                                    )
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child("Following"),
                                    ),
                            )
                        }),
                ),
            )
        })
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(if small { 8. } else { 20. }))
                .pb(px(if small { 6. } else { 18. }))
                .pt(px(8.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                // `/skill` Autocomplete Popup
                .when(!skill_matches.is_empty(), |el| {
                    let mut popup = div()
                        .w_full()
                        .max_w(px(780.0))
                        .mx_auto()
                        .p(px(6.0))
                        .rounded(px(GestuRadius::CARD))
                        .bg(argb_to_hsla(palette.surface_container_high))
                        .border_1()
                        .border_color(argb_to_hsla(palette.outline_variant))
                        .shadow_md()
                        .flex()
                        .flex_col()
                        .gap(px(2.0));
                    for (sid, sname, sdesc, insert_text) in skill_matches {
                        let comp_pick = composer.clone();
                        popup = popup.child(
                            div()
                                .id(SharedString::from(format!("skill-ac-{sid}")))
                                .cursor_pointer()
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::CONTROL))
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .on_click(move |_, window, cx| {
                                    comp_pick.update(cx, |st, cx_in| {
                                        st.set_value(insert_text.clone(), window, cx_in);
                                    });
                                    cx.refresh_windows();
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .font_family("JetBrains Mono")
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.primary))
                                                .child(format!("/{sid}")),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(sname),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_right()
                                        .text_size(px(11.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(sdesc),
                                ),
                        );
                    }
                    el.child(popup)
                })
                // `@`-file mention popup (S9f), styled like `/skill` above
                .when(!mention_matches.is_empty(), |el| {
                    let mut popup = div()
                        .w_full()
                        .max_w(px(780.0))
                        .mx_auto()
                        .p(px(6.0))
                        .rounded(px(GestuRadius::CARD))
                        .bg(argb_to_hsla(palette.surface_container_high))
                        .border_1()
                        .border_color(argb_to_hsla(palette.outline_variant))
                        .shadow_md()
                        .flex()
                        .flex_col()
                        .gap(px(2.0));
                    for (_start, path) in mention_matches {
                        let comp_pick = composer.clone();
                        let path_pick = path.clone();
                        let reveal_abs = workspace_root_for_paths.join(&path);
                        let on_file_ctx = callbacks.on_open_file_context_menu.clone();
                        popup = popup.child(
                            div()
                                .id(SharedString::from(format!("mention-ac-{path}")))
                                .cursor_pointer()
                                .w_full()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::CONTROL))
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                    cx.stop_propagation();
                                    on_file_ctx(ev.position, reveal_abs.clone(), window, cx);
                                })
                                .on_click(move |_, window, cx| {
                                    let cur = comp_pick.read(cx).value().to_string();
                                    if let Some((s, _)) = mention_query(&cur) {
                                        let next = apply_mention(&cur, s, &path_pick);
                                        comp_pick.update(cx, |st, cx_in| {
                                            st.set_value(&next, window, cx_in);
                                        });
                                    }
                                    cx.refresh_windows();
                                })
                                .child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.primary))
                                        .truncate()
                                        .child(format!("@{path}")),
                                ),
                        );
                    }
                    el.child(popup)
                })
                // Elevated Hands-Free Voice Card (frost-bordered, pulsing orb, 12-bar meter)
                .when(voice_on, |el| {
                    el.child(render_voice_card(
                        ctrl,
                        palette,
                        voice_phase,
                        is_dictating,
                        &dictation_partial,
                        content_width_px < 640.,
                    ))
                })
                // Live Dictation Partial Preview
                .when(
                    !voice_on && is_dictating && !dictation_partial.is_empty(),
                    |el| {
                        el.child(
                            div()
                                .w_full()
                                .max_w(px(780.0))
                                .mx_auto()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::CHIP))
                                .bg(argb_to_hsla(palette.secondary_container))
                                .border_1()
                                .border_color(argb_alpha(palette.secondary, 0.42))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(icon(
                                    IconName::Mic,
                                    px(14.0),
                                    argb_to_hsla(palette.on_secondary_container),
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(argb_to_hsla(palette.on_secondary_container))
                                        .child(dictation_partial.clone()),
                                ),
                        )
                    },
                )
                // Main Composer Dock (28px radius, surface_container_high, primary@34% focus border)
                .child(
                    div()
                        .w_full()
                        .max_w(px(780.0))
                        .mx_auto()
                        .rounded(px(28.0))
                        .bg(argb_to_hsla(palette.surface_container_high))
                        .border_1()
                        .border_color(composer_border)
                        .px(px(if small { 9. } else { 16. }))
                        .py(px(if small { 6. } else { 12. }))
                        .flex()
                        .flex_col()
                        .relative()
                        .gap(px(8.0))
                        .when(!pending_views.is_empty(), |el| {
                            let mut row = div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0));
                            for att in pending_views {
                                let i = att.index;
                                let c_rem = ctrl.clone();
                                let att_uri_opt = att.uri.clone();
                                let on_file_ctx_att = callbacks.on_open_file_context_menu.clone();
                                if let Some(img_handle) = att.image {
                                    let preview_cb = callbacks.on_open_image_preview.clone();
                                    let preview_img = Arc::clone(&img_handle);
                                    let preview_lbl = att.label.clone();
                                    row = row.child(
                                        div()
                                            .relative()
                                            .w(px(58.0))
                                            .h(px(58.0))
                                            .rounded(px(GestuRadius::CONTROL))
                                            .border_1()
                                            .border_color(line)
                                            .overflow_hidden()
                                            .when_some(att_uri_opt, |el, uri| {
                                                el.on_mouse_down(
                                                    MouseButton::Right,
                                                    move |ev, window, cx| {
                                                        cx.stop_propagation();
                                                        on_file_ctx_att(
                                                            ev.position,
                                                            PathBuf::from(&uri),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )
                                            })
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("att-prev-{i}")))
                                                    .cursor_pointer()
                                                    .size_full()
                                                    .on_click(move |_, _, cx| {
                                                        preview_cb(
                                                            preview_lbl.clone(),
                                                            Arc::clone(&preview_img),
                                                            cx,
                                                        );
                                                    })
                                                    .child(
                                                        img(ImageSource::Image(img_handle))
                                                            .size_full()
                                                            .object_fit(ObjectFit::Cover),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("att-rem-{i}")))
                                                    .cursor_pointer()
                                                    .absolute()
                                                    .top(px(3.0))
                                                    .right(px(3.0))
                                                    .w(px(18.0))
                                                    .h(px(18.0))
                                                    .rounded(px(GestuRadius::PILL))
                                                    .bg(argb_alpha(palette.background, 0.85))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_click(move |_, _, cx| {
                                                        c_rem.remove_pending_attachment(i);
                                                        cx.refresh_windows();
                                                    })
                                                    .child(icon(
                                                        IconName::X,
                                                        px(11.0),
                                                        argb_to_hsla(palette.on_background),
                                                    )),
                                            ),
                                    );
                                } else {
                                    row = row.child(
                                        div()
                                            .id(SharedString::from(format!("att-rem-{i}")))
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(GestuRadius::SMALL))
                                            .bg(argb_to_hsla(palette.surface_container))
                                            .border_1()
                                            .border_color(line)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .when_some(att_uri_opt, |el, uri| {
                                                el.on_mouse_down(
                                                    MouseButton::Right,
                                                    move |ev, window, cx| {
                                                        cx.stop_propagation();
                                                        on_file_ctx_att(
                                                            ev.position,
                                                            PathBuf::from(&uri),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )
                                            })
                                            .on_click(move |_, _, cx| {
                                                c_rem.remove_pending_attachment(i);
                                                cx.refresh_windows();
                                            })
                                            .child(icon(
                                                IconName::FileText,
                                                px(13.0),
                                                argb_to_hsla(palette.on_surface_variant),
                                            ))
                                            .child(att.label)
                                            .child(icon(
                                                IconName::X,
                                                px(12.0),
                                                argb_to_hsla(palette.on_surface_variant),
                                            )),
                                    );
                                }
                            }
                            el.child(row)
                        })
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(crate::ui::composer::icon_button(
                                    "attach-file-btn",
                                    IconName::Paperclip,
                                    palette,
                                    false,
                                    move |_, cx| {
                                        let c = ctrl_attach.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || rfd::FileDialog::new().pick_files(),
                                            move |paths, _| {
                                                for p in paths {
                                                    let _ = c.add_attachment_from_path(&p);
                                                }
                                            },
                                        );
                                    },
                                ))
                                .child(div().flex_1().min_w_0().child(
                                    Textarea::new(composer).appearance(false).bordered(false),
                                ))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .px(px(4.0))
                                        .py(px(2.0))
                                        .rounded(px(GestuRadius::PILL))
                                        .bg(argb_to_hsla(palette.surface_container))
                                        .border_1()
                                        .border_color(line)
                                        .when(!voice_on, |row| {
                                            row.child(crate::ui::composer::icon_button(
                                                "mic-dictate-btn",
                                                if is_dictating {
                                                    IconName::AudioLines
                                                } else {
                                                    IconName::Mic
                                                },
                                                palette,
                                                is_dictating,
                                                move |_, cx| {
                                                    ctrl_mic.toggle_dictation();
                                                    cx.refresh_windows();
                                                },
                                            ))
                                        })
                                        .child({
                                            let c_voice = ctrl.clone();
                                            let color = if voice_on {
                                                palette.secondary
                                            } else {
                                                palette.primary
                                            };
                                            div()
                                                .id("voice-mode-btn")
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .px(px(if resp.composer_show_voice_label {
                                                    10.0
                                                } else {
                                                    8.0
                                                }))
                                                .h(px(30.0))
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(argb_alpha(color, 0.10))
                                                .hover(move |s| s.bg(argb_alpha(color, 0.19)))
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(color))
                                                .child(icon(
                                                    IconName::AudioLines,
                                                    px(16.),
                                                    argb_to_hsla(color),
                                                ))
                                                .when(resp.composer_show_voice_label, |btn| {
                                                    btn.child(if voice_on {
                                                        "Live"
                                                    } else {
                                                        "Voice"
                                                    })
                                                })
                                                .on_click(move |_, _, cx| {
                                                    c_voice.toggle_voice_mode();
                                                    cx.refresh_windows();
                                                })
                                        }),
                                ),
                        )
                        .child({
                            let show_session_toggles =
                                !messages.is_empty() || full_access || !memory_writes_enabled;
                            let mut left = div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(crate::ui::composer::model_chip_sized(
                                    ctrl,
                                    palette,
                                    resp.composer_model_max_w,
                                ));
                            let thinking_el = if resp.composer_show_thinking {
                                crate::ui::composer::thinking_chip(ctrl, palette)
                            } else {
                                None
                            };
                            if let Some(th) = thinking_el {
                                left = left.child(th);
                            }
                            if resp.composer_show_thinking
                                && let Some(pill) =
                                    crate::ui::composer::local_engine_pill(ctrl, palette)
                            {
                                left = left.child(pill);
                            }
                            if show_session_toggles && resp.composer_show_memory_chip {
                                left = left.child(crate::ui::composer::memory_writes_chip(
                                    ctrl,
                                    palette,
                                    resp.composer_compact_chips,
                                ));
                            }
                            // Keep the active full access warning visible even on a new chat.
                            if show_session_toggles && resp.composer_show_turbo_chip {
                                left = left.child(crate::ui::composer::turbo_chip_sized(
                                    ctrl,
                                    palette,
                                    resp.composer_compact_chips,
                                ));
                            }
                            if resp.composer_show_overflow {
                                left = left.child(crate::ui::composer::composer_overflow_button(
                                    ctrl,
                                    palette,
                                    win_width_px,
                                    !resp.composer_show_thinking,
                                    !resp.composer_show_memory_chip,
                                    !resp.composer_show_turbo_chip,
                                ));
                            }
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(left)
                                .when(is_streaming, |el| {
                                    el.child(
                                        div()
                                            .id("steer-msg-btn")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .h(px(34.0))
                                            .px(px(13.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .flex()
                                            .items_center()
                                            .bg(argb_to_hsla(palette.secondary_container))
                                            .border_1()
                                            .border_color(argb_alpha(palette.secondary, 0.40))
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(
                                                palette.on_secondary_container,
                                            ))
                                            .on_click(move |_, window, cx| {
                                                let text =
                                                    comp_for_steer.read(cx).value().to_string();
                                                if !text.trim().is_empty() {
                                                    comp_for_steer_clear.update(cx, |st, cx_in| {
                                                        st.set_value("", window, cx_in);
                                                    });
                                                    ctrl_steer.send_user_message(text);
                                                }
                                            })
                                            .child("Steer"),
                                    )
                                    .child(
                                        div()
                                            .id("stop-stream-btn")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .w(px(40.0))
                                            .h(px(40.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(argb_to_hsla(palette.error_container))
                                            .border_1()
                                            .border_color(argb_alpha(palette.error, 0.45))
                                            .hover(|s| s.bg(argb_alpha(palette.error, 0.35)))
                                            .on_click(move |_, _, _| {
                                                ctrl_stop.stop_streaming();
                                            })
                                            .child(icon(
                                                IconName::Square,
                                                px(15.0),
                                                argb_to_hsla(palette.on_error_container),
                                            )),
                                    )
                                })
                                .when(!is_streaming && speaking_id.is_some(), |el| {
                                    el.child(
                                        div()
                                            .id("stop-speaking-composer-btn")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .h(px(36.0))
                                            .px(px(12.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .bg(argb_to_hsla(palette.error_container))
                                            .border_1()
                                            .border_color(argb_alpha(palette.error, 0.45))
                                            .hover(|s| s.bg(argb_alpha(palette.error, 0.35)))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_error_container))
                                            .on_click(move |_, _, cx| {
                                                ctrl_stop_voice.stop_speaking();
                                                ctrl_stop_voice.resume_voice_listening();
                                                cx.refresh_windows();
                                            })
                                            .child(icon(
                                                IconName::VolumeX,
                                                px(14.0),
                                                argb_to_hsla(palette.on_error_container),
                                            ))
                                            .child("Stop"),
                                    )
                                })
                                .when(!is_streaming, |el| {
                                    el.child(
                                        div()
                                            .id("send-msg-btn")
                                            .flex_shrink_0()
                                            .w(px(40.0))
                                            .h(px(40.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(if has_draft {
                                                argb_to_hsla(palette.primary)
                                            } else {
                                                argb_alpha(palette.on_surface_variant, 0.16)
                                            })
                                            .when(has_draft, |b| {
                                                b.cursor_pointer().hover(|s| {
                                                    s.bg(argb_alpha(palette.primary, 0.88))
                                                })
                                            })
                                            .on_click(move |_, window, cx| {
                                                let text =
                                                    comp_for_send.read(cx).value().to_string();
                                                if text.trim().is_empty()
                                                    && pending_attachment_count == 0
                                                {
                                                    return;
                                                }
                                                crate::ui::home::submit(
                                                    &ctrl_send,
                                                    &comp_for_clear,
                                                    text,
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .child(icon(
                                                IconName::ArrowUp,
                                                px(18.0),
                                                if has_draft {
                                                    argb_to_hsla(palette.on_primary)
                                                } else {
                                                    argb_alpha(palette.on_surface_variant, 0.55)
                                                },
                                            )),
                                    )
                                })
                        }),
                )
                // S9a: idle hint line removed (extra text); the streaming
                // variant stays — it teaches steering exactly when relevant.
                .when(is_streaming, |el| {
                    el.child(
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .text_size(px(crate::ui::tokens::GestuTypeScale::CAPTION))
                            .text_color(argb_alpha(palette.on_surface_variant, 0.62))
                            .child("Enter steers the reply · Esc stops"),
                    )
                }),
        );

    let show_horizon = messages.is_empty() && !is_streaming;
    if !show_horizon {
        ctrl.home.expanded.store(false, Ordering::Relaxed);
    }
    let follow_up = if !show_horizon && !is_streaming && editing_message.is_none() {
        reply_review.render(ctrl, palette, &messages, composer, window, cx_app)
    } else {
        None
    };
    let (home_el, bottom_dock) = if show_horizon {
        (
            Some(
                render_horizon_home(ctrl, palette, composer_block, composer, window)
                    .into_any_element(),
            ),
            None,
        )
    } else {
        crate::ui::horizon::home_hidden();
        (None, Some(composer_block))
    };

    // Streaming live pill text for top bar (live tok/s + TTFT while streaming)
    let streaming_topbar_label = if is_streaming {
        let (live_tps, live_ttft) = ctrl.active_runtime().live_stream_metrics();
        let tps = last_telemetry
            .as_ref()
            .map(|t| t.tok_per_sec)
            .filter(|v| *v > 0.0)
            .or(live_tps);
        if let Some(rate) = tps {
            if let Some(ttft) = live_ttft {
                Some(format!("Answering · {rate:.1} tok/s · TTFT {ttft:.1}s"))
            } else {
                Some(format!("Answering · {rate:.1} tok/s"))
            }
        } else if let Some(elap) = stream_elapsed {
            Some(format!("Answering · {elap:.1}s"))
        } else {
            Some("Answering…".to_string())
        }
    } else {
        None
    };

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(palette.background))
        // Quiet Header Bar (52px) + gold-to-frost hairline below
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .h(px(if small { 42. } else { 52. }))
                        .when(compact_nav, |r| r.child(crate::ui::composer::navigation_button(ctrl, palette)))
                        .px(px(if resp.header_show_today { 20.0 } else { 12.0 }))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                // Only show header model pill on active chat (on Home the composer chip is the single model selector)
                                .when(!show_horizon, |el| {
                                    el.child(crate::ui::composer::header_model_pill_sized(
                                        ctrl,
                                        palette,
                                        resp.header_model_max_w,
                                    ))
                                })
                                .when(show_horizon, |el| {
                                    el.child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(7.0))
                                            .child(
                                                div()
                                                    .w(px(7.0))
                                                    .h(px(7.0))
                                                    .rounded(px(GestuRadius::PILL))
                                                    .bg(argb_to_hsla(palette.primary)),
                                            )
                                            .child(
                                                div()
                                                    .font_family("Cinzel")
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(argb_alpha(
                                                        palette.on_background,
                                                        0.82,
                                                    ))
                                                    .child("HOME"),
                                            ),
                                    )
                                })
                                .when_some(
                                    streaming_topbar_label
                                        .filter(|_| resp.header_show_status_pills),
                                    |el, label| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(10.0))
                                                .py(px(4.0))
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(argb_alpha(palette.primary, 0.14))
                                                .border_1()
                                                .border_color(argb_alpha(palette.primary, 0.42))
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .w(px(6.5))
                                                        .h(px(6.5))
                                                        .rounded(px(GestuRadius::PILL))
                                                        .bg(argb_to_hsla(palette.primary)),
                                                )
                                                .child(
                                                    div()
                                                        .whitespace_nowrap()
                                                        .font_family("JetBrains Mono")
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(argb_to_hsla(palette.primary))
                                                        .child(label),
                                                ),
                                        )
                                    },
                                )
                                .when(total_privacy && resp.header_show_status_pills, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .bg(argb_to_hsla(sem.status_ok_container))
                                            .border_1()
                                            .border_color(argb_alpha(sem.status_ok, 0.45))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .child(icon(
                                                IconName::ShieldCheck,
                                                px(12.5),
                                                argb_to_hsla(sem.on_status_ok_container),
                                            ))
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(
                                                        sem.on_status_ok_container,
                                                    ))
                                                    .child("Total Privacy"),
                                            ),
                                    )
                                })
                                .when(full_access && resp.header_show_status_pills, |el| {
                                    el.child(
                                        div()
                                            .id("header-full-access-pill")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .bg(argb_to_hsla(palette.error_container))
                                            .border_1()
                                            .border_color(argb_alpha(palette.error, 0.55))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_error_container))
                                            .on_click(move |_, _, cx| {
                                                ctrl_full_access.disable_full_access();
                                                cx.refresh_windows();
                                            })
                                            .child("Full Access")
                                            .child(icon(
                                                IconName::X,
                                                px(11.5),
                                                argb_to_hsla(palette.on_error_container),
                                            )),
                                    )
                                })
                                .when(
                                    !memory_writes_enabled
                                        && memory_master_enabled
                                        && resp.header_show_status_pills,
                                    |el| {
                                        let ctrl_mem_pill = ctrl.clone();
                                        el.child(
                                            div()
                                                .id("header-memory-paused-pill")
                                                .cursor_pointer()
                                                .flex_shrink_0()
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(argb_to_hsla(sem.status_warn_container))
                                                .border_1()
                                                .border_color(argb_alpha(sem.status_warn, 0.55))
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(5.0))
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(
                                                    sem.on_status_warn_container,
                                                ))
                                                .on_click(move |_, _, cx| {
                                                    ctrl_mem_pill
                                                        .settings
                                                        .set_memory_writes_enabled(true);
                                                    cx.refresh_windows();
                                                })
                                                .child(icon(
                                                    IconName::Pause,
                                                    px(11.5),
                                                    argb_to_hsla(sem.on_status_warn_container),
                                                ))
                                                .child("No Memories")
                                                .child(icon(
                                                    IconName::X,
                                                    px(11.0),
                                                    argb_to_hsla(sem.on_status_warn_container),
                                                )),
                                        )
                                    },
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                // Dry-Run pill shown inline ONLY when enabled and space permits
                                .when(dry_run && resp.header_show_status_pills, |row| {
                                    row.child(
                                        div()
                                            .id("header-dry-run-toggle")
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .bg(argb_to_hsla(sem.status_warn_container))
                                            .border_1()
                                            .border_color(argb_alpha(sem.status_warn, 0.55))
                                            .hover(|s| s.opacity(0.90))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(sem.on_status_warn_container))
                                            .on_click(move |_, _, cx| {
                                                ctrl_dry_run.toggle_dry_run();
                                                cx.refresh_windows();
                                            })
                                            .child("Dry-Run: ON")
                                            .child(icon(
                                                IconName::X,
                                                px(11.5),
                                                argb_to_hsla(sem.on_status_warn_container),
                                            )),
                                    )
                                })
                                // Compact Today pill with open-item badge (collapses into `⋯` on narrow windows)
                                .when(resp.header_show_today, |row| {
                                    row.child(
                                        div()
                                            .id("header-today-pill")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(11.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .bg(if today_drawer_open && win_width_px >= 1180.0 {
                                                argb_to_hsla(palette.secondary_container)
                                            } else {
                                                argb_to_hsla(palette.surface_container)
                                            })
                                            .border_1()
                                            .border_color(
                                                if today_drawer_open && win_width_px >= 1180.0 {
                                                    argb_alpha(palette.secondary, 0.55)
                                                } else {
                                                    line
                                                },
                                            )
                                            .hover(|s| {
                                                s.bg(argb_to_hsla(palette.surface_container_high))
                                            })
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .on_click(move |_, win, cx| {
                                                let w = f32::from(win.bounds().size.width);
                                                if w >= 1180.0 {
                                                    let prev = ctrl_today_top
                                                        .today_drawer_open
                                                        .load(Ordering::SeqCst);
                                                    ctrl_today_top
                                                        .today_drawer_open
                                                        .store(!prev, Ordering::SeqCst);
                                                } else {
                                                    *write_recover(&ctrl_today_top.active_route) =
                                                        AppRoute::Today;
                                                }
                                                cx.refresh_windows();
                                            })
                                            .child(icon(
                                                IconName::CalendarDays,
                                                px(13.5),
                                                argb_to_hsla(
                                                    if today_drawer_open && win_width_px >= 1180.0 {
                                                        palette.on_secondary_container
                                                    } else {
                                                        palette.secondary
                                                    },
                                                ),
                                            ))
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(argb_to_hsla(
                                                        if today_drawer_open
                                                            && win_width_px >= 1180.0
                                                        {
                                                            palette.on_secondary_container
                                                        } else {
                                                            palette.on_background
                                                        },
                                                    ))
                                                    .child("Today"),
                                            )
                                            .when(open_focus_count > 0, |pill| {
                                                pill.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(GestuRadius::PILL))
                                                        .bg(argb_to_hsla(palette.primary_container))
                                                        .font_family("JetBrains Mono")
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(argb_to_hsla(
                                                            palette.on_primary_container,
                                                        ))
                                                        .child(open_focus_count.to_string()),
                                                )
                                            }),
                                    )
                                })
                                // Theme quick-cycle pill (collapses into `⋯` when narrow/medium)
                                .when(resp.header_show_theme, |row| {
                                    row.child(
                                        div()
                                            .id("header-theme-toggle")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(11.0))
                                            .rounded(px(GestuRadius::PILL))
                                            .bg(argb_to_hsla(palette.surface_container))
                                            .border_1()
                                            .border_color(line)
                                            .hover(|s| {
                                                s.bg(argb_to_hsla(palette.surface_container_high))
                                            })
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .on_click(move |_, _, cx| {
                                                let all = ThemeMode::ALL;
                                                let cur = ctrl_theme.settings.theme_mode();
                                                let idx = all
                                                    .iter()
                                                    .position(|&m| m == cur)
                                                    .unwrap_or(0);
                                                let next = all[(idx + 1) % all.len()];
                                                ctrl_theme.settings.set_theme_mode(next);
                                                let _ = ctrl_theme
                                                    .ui_tx
                                                    .send(UiNotification::ThemeChanged);
                                                cx.refresh_windows();
                                            })
                                            .child(icon(
                                                IconName::Palette,
                                                px(13.0),
                                                argb_to_hsla(palette.on_surface_variant),
                                            ))
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_size(px(12.0))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(
                                                        ctrl.settings.theme_mode().display_name(),
                                                    ),
                                            ),
                                    )
                                })
                                .when(content_width_px >= 610., |b| b.child(super::work::toggle(ctrl, palette, content_width_px >= 980.)))
                                .child(super::agents::toggle_button(ctrl, palette, content_width_px >= 980., agents_visible && !super::work::enabled(ctrl)))
                                // Overflow ⋯ dot menu (always reachable; highlights hidden active states)
                                .child({
                                    let alert_color = if !resp.header_show_status_pills {
                                        if full_access {
                                            Some(palette.error)
                                        } else if !memory_writes_enabled || dry_run {
                                            Some(sem.status_warn)
                                        } else if total_privacy {
                                            Some(sem.status_ok)
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    };
                                    crate::ui::composer::header_overflow_button(
                                        ctrl,
                                        palette,
                                        win_width_px,
                                        open_focus_count,
                                        alert_color,
                                    )
                                }),
                        ),
                )
                .child(bar_hairline(palette)),
        )
        // S30: conversation-store failure banner (dismissible).
        .when_some(ctrl.db_issue(), |el, issue| {
            let c_clear = ctrl.clone();
            el.child(
                div()
                    .w_full()
                    .max_w(px(780.0))
                    .mx_auto()
                    .px(px(24.0))
                    .pt(px(12.0))
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(GestuRadius::CARD))
                            .border_1()
                            .border_color(argb_alpha(palette.error, 0.45))
                            .bg(argb_to_hsla(palette.error_container))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .text_color(argb_to_hsla(palette.on_error_container))
                                    .child(issue),
                            )
                            .child(
                                div()
                                    .id("chat-db-issue-dismiss")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_error_container))
                                    .on_click(move |_, _, cx| {
                                        c_clear.clear_db_issue();
                                        let _ = c_clear
                                            .ui_tx
                                            .send(crate::state::UiNotification::Refresh);
                                        cx.refresh_windows();
                                    })
                                    .child("Dismiss"),
                            ),
                    ),
            )
        })
        // Global 5-Gate Approval Banner Area
        .when_some(action_req, |el, req| {
            let g_allow = ctrl.gates.action.clone();
            let g_session = ctrl.gates.action.clone();
            let g_deny = ctrl.gates.action.clone();
            let req_id = req.id;
            let allow_session_pill = req.action_type.allows_session_consent()
            .then(|| {
                div()
                    .id(SharedString::from("gate-action-allow-session"))
                    .cursor_pointer()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(GestuRadius::SMALL))
                    .bg(argb_to_hsla(palette.surface_container_high))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(argb_to_hsla(palette.primary))
                    .on_click(move |_, _, cx| {
                        g_session.respond_allow_session(req_id);
                        cx.refresh_windows();
                    })
                    .child("Allow for session")
                    .into_any_element()
            });
            el.child(approval_banner_with_edit(
                "gate-action",
                palette,
                &format!(
                    "Confirm action: {}{}",
                    req.title,
                    approval_depth_suffix(ctrl.gates.action.pending_count())
                ),
                &if req.action_type == gestu_tools::gates::DestructiveActionType::ShellCommand {
                    let folder = req.details.iter().find(|(k, _)| k == "Workspace").map(|(_, v)| v.as_str()).unwrap_or("Default workspace");
                    let command = req.details.iter().find(|(k, _)| k == "Command").map(|(_, v)| v.as_str()).unwrap_or(&req.target_name);
                    format!("PowerShell · current process privileges · {folder}\n{command}\nAllow once or choose a session grant. Audit in Settings → Tools.")
                } else { req.review_text() },
                move || {
                    g_allow.respond(req_id, true);
                },
                move || {
                    g_deny.respond(req_id, false);
                },
                allow_session_pill,
            ))
        })
        .when_some(root_req, |el, req| {
            let g_allow = ctrl.gates.root.clone();
            let g_deny = ctrl.gates.root.clone();
            let req_id = req.id;
            el.child(approval_banner(
                "gate-root",
                palette,
                &format!(
                    "Allow this administrator command once?{}",
                    approval_depth_suffix(ctrl.gates.root.pending_count())
                ),
                &req.command,
                move || {
                    g_allow.respond(req_id, true);
                },
                move || {
                    g_deny.respond(req_id, false);
                },
            ))
        })
        .when_some(mem_req, |el, req| {
            let g_allow = ctrl.gates.memory.clone();
            let g_deny = ctrl.gates.memory.clone();
            let req_id = req.id;
            let outcome = if req.is_forget {
                gestu_tools::gates::MemoryConsentOutcome::Forget
            } else {
                gestu_tools::gates::MemoryConsentOutcome::Keep
            };
            el.child(approval_banner(
                "gate-memory",
                palette,
                &format!(
                    "{}{}",
                    if req.is_forget { "Forget this memory?" } else { "Approve memory change?" },
                    approval_depth_suffix(ctrl.gates.memory.pending_count())
                ),
                &format!("{}: {}", req.key, req.content),
                move || {
                    g_allow.respond(req_id, outcome);
                },
                move || {
                    g_deny.respond(
                        req_id,
                        gestu_tools::gates::MemoryConsentOutcome::Dismiss,
                    );
                },
            ))
        })
        .when_some(plan_req, |el, req| {
            let g_allow = ctrl.gates.plan.clone();
            let g_deny = ctrl.gates.plan.clone();
            let req_id = req.id;
            if callbacks.plan_editor.editing_id() == Some(req_id) {
                el.child(crate::ui::approvals::render_plan_edit_card(
                    ctrl,
                    palette,
                    &callbacks.plan_editor,
                    &req,
                    "gate-plan",
                ))
            } else {
                let editor_click = callbacks.plan_editor.clone();
                let req_click = req.clone();
                let g_ws = ctrl.gates.plan.clone();
                let extra_pills = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from("gate-plan-workspace"))
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.surface_container_high))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(argb_to_hsla(palette.primary))
                            .on_click(move |_, _, cx| {
                                g_ws.respond(
                                    req_id,
                                    gestu_tools::gates::PlanApprovalDecision::ApproveWorkspaceForTurn,
                                );
                                cx.refresh_windows();
                            })
                            .child("Allow workspace"),
                    )
                    .child(
                        div()
                            .id(SharedString::from("gate-plan-edit"))
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.surface_container_high))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(argb_to_hsla(palette.on_background))
                            .on_click(move |_, window, app| {
                                editor_click.begin(window, app, &req_click);
                            })
                            .child("Edit"),
                    );
                el.child(approval_banner_with_edit(
                    "gate-plan",
                    palette,
                    &format!(
                        "Approve plan: {}{}",
                        req.title,
                        approval_depth_suffix(ctrl.gates.plan.pending_count())
                    ),
                    &format_plan_steps(&req.steps),
                    move || {
                        g_allow.respond(
                            req_id,
                            gestu_tools::gates::PlanApprovalDecision::ApproveOnce,
                        );
                    },
                    move || {
                        g_deny.respond(req_id, gestu_tools::gates::PlanApprovalDecision::Cancel);
                    },
                    Some(extra_pills.into_any_element()),
                ))
            }
        })
        .when_some(soul_req, |el, req| {
            let g_allow = ctrl.gates.soul.clone();
            let g_deny = ctrl.gates.soul.clone();
            let req_id = req.id;
            el.child(approval_banner(
                "gate-soul",
                palette,
                &format!(
                    "Soul update approval{}",
                    approval_depth_suffix(ctrl.gates.soul.pending_count())
                ),
                &req.addition,
                move || {
                    g_allow.respond(req_id, true);
                },
                move || {
                    g_deny.respond(req_id, false);
                },
            ))
        })
        .when_some(home_el, |el, home| el.child(home))
        // Scrollable Transcript
        .when(!show_horizon, |el| {
            el.child(
                div()
                    .id("chat-transcript")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&transcript_scroll)
                    .vertical_scrollbar(&transcript_scroll)
                    .child(
                        div()
                            .w_full()
                            .max_w(px(780.0))
                            .mx_auto()
                            .px(px(if small { 10. } else { 24. }))
                            .py(px(if small { 12. } else { 24. }))
                            .flex()
                            .flex_col()
                            .gap(px(22.0))
                            .children(rendered_messages)
                            .when(is_streaming, |el| {
                                let status_label = if let Some(progress)=active_tools.iter()
                                    .find_map(|t|t.progress(std::time::Instant::now())) {
                                    progress
                                } else if stream_status.is_empty() {
                                    "Answering…".to_string()
                                } else {
                                    stream_status.clone()
                                };
                                let elapsed_pill = stream_elapsed.map(|s| format!("{s:.1}s"));
                                let rail = assistant_ledger_rail(palette, false);
                                el.child(
                                    div()
                                        .w_full()
                                        .max_w(px(720.0))
                                        .min_w_0()
                                        .flex()
                                        .flex_row()
                                        .items_stretch()
                                        .child(rail)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .pl(px(GestuSpacing::MD))
                                                .flex()
                                                .flex_col()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .flex_wrap()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .child(
                                                            div()
                                                                .px(px(9.0))
                                                                .py(px(3.0))
                                                                .rounded(px(GestuRadius::PILL))
                                                                .bg(argb_alpha(
                                                                    palette.primary,
                                                                    0.10,
                                                                ))
                                                                .border_1()
                                                                .border_color(argb_alpha(
                                                                    palette.primary,
                                                                    0.28,
                                                                ))
                                                                .flex()
                                                                .flex_row()
                                                                .items_center()
                                                                .gap(px(6.0))
                                                                .child(icon(
                                                                    IconName::Sparkles,
                                                                    px(12.5),
                                                                    argb_to_hsla(palette.primary),
                                                                ))
                                                                .child(
                                                                    div()
                                                                        .text_size(px(11.5))
                                                                        .font_weight(
                                                                            FontWeight::MEDIUM,
                                                                        )
                                                                        .text_color(argb_to_hsla(
                                                                            palette.primary,
                                                                        ))
                                                                        .child(status_label),
                                                                ),
                                                        )
                                                        .when_some(elapsed_pill, |row, elap| {
                                                            row.child(
                                                                div()
                                                                    .font_family("JetBrains Mono")
                                                                    .text_size(px(11.0))
                                                                    .text_color(argb_alpha(
                                                                        palette.on_surface_variant,
                                                                        0.75,
                                                                    ))
                                                                    .child(elap),
                                                            )
                                                        })
                                                        .when(pending_steer_count > 0, |row| {
                                                            row.child(
                                                                div()
                                                                    .px(px(8.0))
                                                                    .py(px(2.0))
                                                                    .rounded(px(GestuRadius::PILL))
                                                                    .bg(argb_to_hsla(
                                                                        palette.secondary_container,
                                                                    ))
                                                                    .text_size(px(11.0))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(argb_to_hsla(
                                                                        palette
                                                                            .on_secondary_container,
                                                                    ))
                                                                    .child(format!(
                                                                        "Steering queued ({pending_steer_count})"
                                                                    )),
                                                            )
                                                        }),
                                                )
                                                .children(live_exchanges.iter().map(|(q,reply)| {
                                                    div().flex().flex_col().gap(px(5.)).rounded(px(10.)).p(px(10.))
                                                        .bg(argb_to_hsla(palette.surface_container))
                                                        .child(div().text_size(px(13.)).text_color(argb_to_hsla(palette.primary)).child(q.clone()))
                                                        .child(if reply.is_empty() { "Pending…".to_owned() } else { reply.clone() })
                                                }))
                                                .when(
                                                    show_thinking && !stream_reasoning.is_empty(),
                                                    |inner| {
                                                        let open = live_reasoning_open;
                                                        let toggle =
                                                            callbacks.on_toggle_reasoning.clone();
                                                        let words = stream_reasoning
                                                            .split_whitespace()
                                                            .count();
                                                        let latest: String = {
                                                            let last = stream_reasoning
                                                                .trim_end()
                                                                .rsplit('\n')
                                                                .find(|l| !l.trim().is_empty())
                                                                .unwrap_or("")
                                                                .trim();
                                                            let chars: Vec<char> =
                                                                last.chars().collect();
                                                            if chars.len() > 140 {
                                                                format!(
                                                                    "…{}",
                                                                    chars[chars.len() - 140..]
                                                                        .iter()
                                                                        .collect::<String>()
                                                                )
                                                            } else {
                                                                last.to_string()
                                                            }
                                                        };
                                                        inner.child(
                                                            div()
                                                                .w_full()
                                                                .min_w_0()
                                                                .flex()
                                                                .flex_col()
                                                                .gap(px(6.0))
                                                                .child(
                                                                    div()
                                                                        .id("live-reasoning-toggle")
                                                                        .cursor_pointer()
                                                                        .w_full()
                                                                        .min_w_0()
                                                                        .px(px(11.0))
                                                                        .py(px(6.0))
                                                                        .rounded(px(
                                                                            GestuRadius::CHIP,
                                                                        ))
                                                                        .bg(argb_alpha(
                                                                            palette.primary,
                                                                            0.08,
                                                                        ))
                                                                        .border_1()
                                                                        .border_color(argb_alpha(
                                                                            palette.primary,
                                                                            0.24,
                                                                        ))
                                                                        .hover(|s| {
                                                                            s.bg(argb_alpha(
                                                                                palette.primary,
                                                                                0.13,
                                                                            ))
                                                                        })
                                                                        .flex()
                                                                        .flex_row()
                                                                        .items_center()
                                                                        .gap(px(8.0))
                                                                        .on_click(
                                                                            move |_, _, cx| {
                                                                                toggle(
                                                                                    LIVE_REASONING_KEY
                                                                                        .to_string(),
                                                                                );
                                                                                cx.refresh_windows(
                                                                                );
                                                                            },
                                                                        )
                                                                        .child(icon(
                                                                            IconName::Brain,
                                                                            px(14.0),
                                                                            argb_to_hsla(
                                                                                palette.primary,
                                                                            ),
                                                                        ))
                                                                        .child(
                                                                            div()
                                                                                .flex_shrink_0()
                                                                                .text_size(px(
                                                                                    12.0,
                                                                                ))
                                                                                .font_weight(
                                                                                    FontWeight::SEMIBOLD,
                                                                                )
                                                                                .text_color(
                                                                                    argb_to_hsla(
                                                                                        palette
                                                                                            .primary,
                                                                                    ),
                                                                                )
                                                                                .child(format!(
                                                                                    "Thinking · {words} words"
                                                                                )),
                                                                        )
                                                                        .when(!open, |row| {
                                                                            row.child(
                                                                                div()
                                                                                    .flex_1()
                                                                                    .min_w_0()
                                                                                    .truncate()
                                                                                    .text_size(px(
                                                                                        12.0,
                                                                                    ))
                                                                                    .italic()
                                                                                    .text_color(
                                                                                        argb_alpha(
                                                                                            palette
                                                                                                .on_surface_variant,
                                                                                            0.8,
                                                                                        ),
                                                                                    )
                                                                                    .child(latest),
                                                                            )
                                                                        })
                                                                        .when(open, |row| {
                                                                            row.child(
                                                                                div().flex_1(),
                                                                            )
                                                                        })
                                                                        .child(icon(
                                                                            if open {
                                                                                IconName::ChevronUp
                                                                            } else {
                                                                                IconName::ChevronDown
                                                                            },
                                                                            px(13.0),
                                                                            argb_to_hsla(
                                                                                palette
                                                                                    .on_surface_variant,
                                                                            ),
                                                                        )),
                                                                )
                                                                .when(open, |col| {
                                                                    col.child(
                                                                        div()
                                                                            .w_full()
                                                                            .min_w_0()
                                                                            .pl(px(12.0))
                                                                            .py(px(4.0))
                                                                            .border_l_2()
                                                                            .border_color(
                                                                                argb_alpha(
                                                                                    palette.primary,
                                                                                    0.40,
                                                                                ),
                                                                            )
                                                                            .text_size(px(13.0))
                                                                            .line_height(px(20.0))
                                                                            .text_color(
                                                                                argb_to_hsla(
                                                                                    palette
                                                                                        .on_surface_variant,
                                                                                ),
                                                                            )
                                                                            .child(
                                                                                render_selectable_text(
                                                                                    "live-reasoning-text",
                                                                                    stream_reasoning.clone(),
                                                                                    palette,
                                                                                    &conv_base_dirs,
                                                                                    false,
                                                                                    live_reasoning_doc_order,
                                                                                    Some(callbacks.on_open_file_context_menu.clone()),
                                                                                ),
                                                                            ),
                                                                    )
                                                                }),
                                                        )
                                                    },
                                                )
                                                .when(
                                                    !active_tools.is_empty(),
                                                    |inner| {
                                                        inner.child(
                                                            div()
                                                                .w_full()
                                                                .min_w_0()
                                                                .flex()
                                                                .flex_col()
                                                                .gap(px(6.0))
                                                                .children(active_tools.iter().enumerate().map(|(t_idx, tool)| {
                                                                    let secs = tool.started_at.elapsed().as_secs();
                                                                    let tool_icon = if tool.is_shell {
                                                                        IconName::Terminal
                                                                    } else if tool.name.starts_with("browser_")
                                                                        || tool.name.starts_with("web_")
                                                                    {
                                                                        IconName::Globe
                                                                    } else if tool.name.starts_with("fs_")
                                                                        || tool.name == "apply_patch"
                                                                    {
                                                                        IconName::FileText
                                                                    } else if tool.name.starts_with("subagent") {
                                                                        IconName::Cpu
                                                                    } else {
                                                                        IconName::Wrench
                                                                    };
                                                                    let mut card = div()
                                                                        .w_full()
                                                                        .min_w_0()
                                                                        .px(px(12.0))
                                                                        .py(px(8.0))
                                                                        .rounded(px(GestuRadius::CHIP))
                                                                        .bg(argb_to_hsla(palette.surface_container))
                                                                        .border_1()
                                                                        .border_color(argb_alpha(palette.primary, 0.28))
                                                                        .flex()
                                                                        .flex_col()
                                                                        .gap(px(5.0))
                                                                        .child(
                                                                            div()
                                                                                .w_full()
                                                                                .flex()
                                                                                .flex_row()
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
                                                                                        .text_color(argb_to_hsla(palette.primary))
                                                                                        .child(icon(
                                                                                            tool_icon,
                                                                                            px(13.0),
                                                                                            argb_to_hsla(palette.primary),
                                                                                        ))
                                                                                        .child(tool.name.clone()),
                                                                                )
                                                                                .child(
                                                                                    div()
                                                                                        .font_family("JetBrains Mono")
                                                                                        .text_size(px(11.0))
                                                                                        .text_color(argb_to_hsla(
                                                                                            palette.on_surface_variant,
                                                                                        ))
                                                                                        .child(format!("running · {secs}s")),
                                                                                ),
                                                                        );
                                                                    let t_order = live_tools_base_doc_order.saturating_add((t_idx as u64) * 2);
                                                                    if !tool.detail.trim().is_empty() {
                                                                        if tool.is_shell {
                                                                            card = card.child(
                                                                                div()
                                                                                    .w_full()
                                                                                    .min_w_0()
                                                                                    .px(px(9.0))
                                                                                    .py(px(6.0))
                                                                                    .rounded(px(6.0))
                                                                                    .bg(argb_to_hsla(palette.surface_container_highest))
                                                                                    .font_family("JetBrains Mono")
                                                                                    .text_size(px(11.5))
                                                                                    .line_height(px(16.5))
                                                                                    .text_color(argb_to_hsla(palette.on_background))
                                                                                    .child(render_selectable_text(
                                                                                        format!("live-tool-detail-{t_idx}"),
                                                                                        format!("$ {}", tool.detail),
                                                                                        palette,
                                                                                        &conv_base_dirs,
                                                                                        false,
                                                                                        t_order,
                                                                                        Some(callbacks.on_open_file_context_menu.clone()),
                                                                                    )),
                                                                            );
                                                                        } else {
                                                                            card = card.child(
                                                                                div()
                                                                                    .w_full()
                                                                                    .min_w_0()
                                                                                    .font_family("JetBrains Mono")
                                                                                    .text_size(px(11.5))
                                                                                    .line_height(px(16.0))
                                                                                    .text_color(argb_to_hsla(palette.on_background))
                                                                                    .child(render_selectable_text(
                                                                                        format!("live-tool-detail-{t_idx}"),
                                                                                        tool.detail.clone(),
                                                                                        palette,
                                                                                        &conv_base_dirs,
                                                                                        true,
                                                                                        t_order,
                                                                                        Some(callbacks.on_open_file_context_menu.clone()),
                                                                                    )),
                                                                            );
                                                                        }
                                                                    }
                                                                    if let Some(sub) = &tool.subtitle {
                                                                        card = card.child(
                                                                            div()
                                                                                .w_full()
                                                                                .min_w_0()
                                                                                .text_size(px(11.0))
                                                                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                                                                .child(render_selectable_text(
                                                                                    format!("live-tool-sub-{t_idx}"),
                                                                                    sub.clone(),
                                                                                    palette,
                                                                                    &conv_base_dirs,
                                                                                    false,
                                                                                    t_order.saturating_add(1),
                                                                                    Some(callbacks.on_open_file_context_menu.clone()),
                                                                                )),
                                                                        );
                                                                    }
                                                                    card
                                                                })),
                                                        )
                                                    },
                                                )
                                                .when(
                                                    !live_voice_caption.trim().is_empty(),
                                                    |inner| {
                                                        let voice_collapsed = ctrl
                                                            .voice_card_collapsed
                                                            .load(Ordering::Relaxed);
                                                        let c_toggle_live = ctrl.clone();
                                                        inner.child(
                                                            div()
                                                                .w_full()
                                                                .min_w_0()
                                                                .px(px(12.0))
                                                                .py(px(if voice_collapsed { 6.0 } else { 8.0 }))
                                                                .rounded(px(GestuRadius::CHIP))
                                                                .bg(argb_alpha(
                                                                    palette.secondary,
                                                                    0.10,
                                                                ))
                                                                .border_1()
                                                                .border_color(argb_alpha(
                                                                    palette.secondary,
                                                                    0.28,
                                                                ))
                                                                .flex()
                                                                .flex_col()
                                                                .gap(px(4.0))
                                                                .child(
                                                                    div()
                                                                        .id("live-voice-caption-toggle")
                                                                        .cursor_pointer()
                                                                        .w_full()
                                                                        .flex()
                                                                        .flex_row()
                                                                        .items_center()
                                                                        .justify_between()
                                                                        .gap(px(8.0))
                                                                        .on_click(move |_, _, cx| {
                                                                            let prev = c_toggle_live
                                                                                .voice_card_collapsed
                                                                                .load(Ordering::Relaxed);
                                                                            c_toggle_live
                                                                                .voice_card_collapsed
                                                                                .store(!prev, Ordering::Relaxed);
                                                                            cx.refresh_windows();
                                                                        })
                                                                        .child(
                                                                            div()
                                                                                .flex_1()
                                                                                .min_w_0()
                                                                                .flex()
                                                                                .flex_row()
                                                                                .items_center()
                                                                                .gap(px(6.0))
                                                                                .child(icon(
                                                                                    IconName::Volume2,
                                                                                    px(12.0),
                                                                                    argb_to_hsla(
                                                                                        palette.secondary,
                                                                                    ),
                                                                                ))
                                                                                .child(
                                                                                    div()
                                                                                        .flex_shrink_0()
                                                                                        .text_size(px(11.0))
                                                                                        .font_weight(
                                                                                            FontWeight::SEMIBOLD,
                                                                                        )
                                                                                        .text_color(argb_to_hsla(
                                                                                            palette.secondary,
                                                                                        ))
                                                                                        .child("Voice Live Update"),
                                                                                )
                                                                                .when(voice_collapsed, |row| {
                                                                                    row.child(
                                                                                        div()
                                                                                            .flex_1()
                                                                                            .min_w_0()
                                                                                            .truncate()
                                                                                            .text_size(px(11.5))
                                                                                            .text_color(argb_to_hsla(
                                                                                                palette.on_surface_variant,
                                                                                            ))
                                                                                            .child(live_voice_caption.clone()),
                                                                                    )
                                                                                }),
                                                                        )
                                                                        .child(icon(
                                                                            if voice_collapsed {
                                                                                IconName::ChevronDown
                                                                            } else {
                                                                                IconName::ChevronUp
                                                                            },
                                                                            px(13.0),
                                                                            argb_to_hsla(
                                                                                palette.on_surface_variant,
                                                                            ),
                                                                        )),
                                                                )
                                                                .when(!voice_collapsed, |col| {
                                                                    col.child(
                                                                        div()
                                                                            .w_full()
                                                                            .max_h(px(120.0))
                                                                            .overflow_y_scrollbar()
                                                                            .text_size(px(13.0))
                                                                            .line_height(px(19.0))
                                                                            .text_color(argb_to_hsla(
                                                                                palette.on_background,
                                                                            ))
                                                                            .child(
                                                                                render_selectable_text(
                                                                                    "live-voice-caption-text",
                                                                                    live_voice_caption
                                                                                        .clone(),
                                                                                    palette,
                                                                                    &conv_base_dirs,
                                                                                    false,
                                                                                    live_voice_doc_order,
                                                                                    Some(callbacks.on_open_file_context_menu.clone()),
                                                                                ),
                                                                            ),
                                                                    )
                                                                }),
                                                        )
                                                    },
                                                )
                                                .when_some(
                                                    rendered_stream_markdown,
                                                    |inner, md_el| inner.child(md_el),
                                                ),
                                        ),
                                )
                            })
                            .when(!active_subagents.is_empty(), |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .px(px(14.0))
                                        .py(px(10.0))
                                        .rounded(px(GestuRadius::CONTROL))
                                        .bg(argb_alpha(palette.primary, 0.08))
                                        .border_1()
                                        .border_color(argb_alpha(palette.primary, 0.24))
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.primary))
                                                .child(icon(
                                                    IconName::Cpu,
                                                    px(13.0),
                                                    argb_to_hsla(palette.primary),
                                                ))
                                                .child(format!(
                                                    "Active Subagent{} ({})",
                                                    if active_subagents.len() == 1 { "" } else { "s" },
                                                    active_subagents.len()
                                                )),
                                        )
                                        .children(active_subagents.iter().map(|sub| {
                                            let secs = sub.elapsed_ms / 1000;
                                            let detail = sub
                                                .active_tool
                                                .as_ref()
                                                .map(|t| format!("running `{t}`"))
                                                .or_else(|| sub.last_activity.clone())
                                                .unwrap_or_else(|| "thinking…".to_string());
                                            let profile_badge = sub
                                                .browser_profile
                                                .as_deref()
                                                .map(|p| format!(" · browser:{p}"))
                                                .unwrap_or_default();
                                            let kill_id = sub.agent_id.clone();
                                            let kill_ctrl = ctrl.clone();
                                            div()
                                                .w_full()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .text_size(px(12.5))
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(format!(
                                                    "{} ({} · {}{}) — {}",
                                                    sub.role, sub.agent_id, sub.mode, profile_badge, detail
                                                ))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .child(
                                                            div()
                                                                .text_size(px(11.5))
                                                                .text_color(argb_to_hsla(
                                                                    palette.on_surface_variant,
                                                                ))
                                                                .child(format!(
                                                                    "{} tool{} · {}s",
                                                                    sub.tool_calls,
                                                                    if sub.tool_calls == 1 { "" } else { "s" },
                                                                    secs
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .id(SharedString::from(format!(
                                                                    "subagent-kill-{}",
                                                                    sub.agent_id
                                                                )))
                                                                .cursor_pointer()
                                                                .px(px(7.0))
                                                                .h(px(22.0))
                                                                .rounded(px(GestuRadius::SMALL))
                                                                .bg(argb_to_hsla(palette.error_container))
                                                                .text_color(argb_to_hsla(palette.on_error_container))
                                                                .flex()
                                                                .flex_row()
                                                                .items_center()
                                                                .gap(px(4.0))
                                                                .text_size(px(11.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .hover(|s| s.opacity(0.88))
                                                                .on_click(move |_, _, app| {
                                                                    let _ = gestu_tools::subagent::SubagentManager::global()
                                                                        .kill(&kill_id, false, &kill_ctrl.data_dir);
                                                                    app.refresh_windows();
                                                                })
                                                                .child(icon(
                                                                    IconName::Square,
                                                                    px(10.0),
                                                                    argb_to_hsla(palette.on_error_container),
                                                                ))
                                                                .child("Stop"),
                                                        ),
                                                )
                                        })),
                                )
                            }),
                    ),
            )
        })
        .when_some(follow_up, |el, review| el.child(review))
        // Composer docked under the transcript (on Home it sits on the waterline instead)
        .when_some(bottom_dock, |el, dock| el.child(dock))
        .when(show_horizon && ctrl.home.expanded.load(Ordering::Relaxed), |el| {
            el.relative().child(crate::ui::home::week_overlay(ctrl, palette))
        })
}

/// Elevated frost-bordered hands-free voice card with pulsing orb, status pill, 12-bar level
/// visualizer, live transcript preview, and End button.
fn render_voice_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    voice_phase: crate::voice::VoicePhase,
    is_dictating: bool,
    dictation_partial: &str,
    compact: bool,
) -> impl IntoElement {
    let c_end = ctrl.clone();
    let c_stop_speak = ctrl.clone();
    let c_interrupt = ctrl.clone();
    let speaking_id = read_recover(&ctrl.is_speaking_msg_id).clone();
    let is_live_narrating = speaking_id
        .as_deref()
        .is_some_and(|id| id.starts_with(crate::voice::LIVE_PROGRESS_SPEECH_PREFIX));
    let live_voice_status = read_recover(&ctrl.voice_live_status).clone();
    let is_barge_in = ctrl.capture.barge_in.load(Ordering::SeqCst);
    let persistent_mic = ctrl.capture.persistent_mic.load(Ordering::SeqCst);
    let (phase_label, phase_icon, is_active_audio) = match voice_phase {
        crate::voice::VoicePhase::Starting => ("Starting mic", IconName::Mic, false),
        crate::voice::VoicePhase::Waiting => ("Wake word", IconName::Mic, true),
        crate::voice::VoicePhase::Processing => ("Transcribing", IconName::AudioLines, false),
        crate::voice::VoicePhase::Listening => (
            if ctrl.dialogue_enabled() && ctrl.active_runtime().is_active() {
                "Listening · Working"
            } else if is_barge_in {
                "Listening (Next)"
            } else {
                "Listening"
            },
            IconName::Mic,
            true,
        ),
        crate::voice::VoicePhase::Thinking => ("Thinking", IconName::Brain, false),
        crate::voice::VoicePhase::Speaking => (
            if is_live_narrating {
                "Narrating"
            } else {
                "Speaking"
            },
            IconName::Volume2,
            true,
        ),
        crate::voice::VoicePhase::Off => ("Idle", IconName::Mic, false),
    };
    let hands_free = ctrl.capture.hands_free.load(Ordering::SeqCst);
    let heard = if voice_phase == crate::voice::VoicePhase::Waiting {
        "Hotwords active · Say “Hey Gestu”, “Hey Agent”, “Hey G”, or “One more thing”".to_string()
    } else if voice_phase == crate::voice::VoicePhase::Starting {
        "Wait for Listening before you speak…".to_string()
    } else if voice_phase == crate::voice::VoicePhase::Processing {
        "Finishing your words…".to_string()
    } else if is_dictating && dictation_partial != "Listening..." && !dictation_partial.is_empty() {
        dictation_partial.to_string()
    } else if voice_phase == crate::voice::VoicePhase::Listening {
        if ctrl.dialogue_enabled()
            && let Some(caption) = ctrl.dialogue.caption()
        {
            caption
        } else if is_barge_in {
            "Listening for your next command — pause to send or say “Chill out” to stop".to_string()
        } else if hands_free {
            "Pause to send · “Go to sleep” waits · “Chill out” stops".to_string()
        } else if persistent_mic {
            "Speak naturally · Say “Hold on” to interrupt or “Chill out” to stop".to_string()
        } else {
            "Speak naturally — I'll respond when you pause".to_string()
        }
    } else if voice_phase == crate::voice::VoicePhase::Thinking {
        if !live_voice_status.trim().is_empty() {
            live_voice_status.clone()
        } else {
            let status_now = ctrl.stream_status.read_recover().clone();
            if !status_now.trim().is_empty() {
                status_now
            } else {
                let reasoning_now = ctrl.stream_reasoning.read_recover().clone();
                let latest_thought = reasoning_now
                    .trim_end()
                    .rsplit('\n')
                    .find(|l| !l.trim().is_empty())
                    .map(|l| gestu_win::tts::prepare_conversational_speech(l))
                    .unwrap_or_default();
                if !latest_thought.is_empty() {
                    latest_thought
                } else {
                    "Thinking through your request…".to_string()
                }
            }
        }
    } else if voice_phase == crate::voice::VoicePhase::Speaking {
        if !live_voice_status.trim().is_empty() {
            live_voice_status.clone()
        } else if persistent_mic {
            "Say “Stop” or “Hold on” to interrupt · “Chill out” to end · Esc to stop".to_string()
        } else {
            "Speaking reply aloud… (click Stop or press Esc to silence)".to_string()
        }
    } else {
        "Getting ready to listen…".to_string()
    };

    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() % 600) as f32 + d.subsec_nanos() as f32 / 1e9)
        .unwrap_or(0.0);
    let pulse = (t * 3.8).sin() * 0.5 + 0.5;
    let orb_ring_alpha = 0.14 + 0.20 * pulse;

    let bars = (0..12).map(|i| {
        let h = if is_active_audio {
            let phase = t * 6.5 + i as f32 * 0.62;
            let env = 1.0 - ((i as f32 - 5.5).abs() / 6.5);
            let wave = (phase.sin() * 0.5 + 0.5) * 0.65 + ((phase * 1.7).cos() * 0.5 + 0.5) * 0.35;
            (5.0 + 18.0 * wave * (0.45 + 0.55 * env)).round()
        } else {
            let gentle = ((t * 2.2 + i as f32 * 0.45).sin() * 0.5 + 0.5) * 4.0;
            (5.0 + gentle).round()
        };
        let col = if voice_phase == crate::voice::VoicePhase::Speaking {
            palette.primary
        } else {
            palette.secondary
        };
        div()
            .w(px(3.0))
            .h(px(h))
            .rounded(px(GestuRadius::PILL))
            .bg(argb_alpha(col, if is_active_audio { 0.88 } else { 0.45 }))
    });

    let collapsed = ctrl.voice_card_collapsed.load(Ordering::Relaxed);
    let c_toggle_hdr = ctrl.clone();
    let c_toggle_btn = ctrl.clone();
    let line = hairline(palette);
    let mic = if voice_phase == crate::voice::VoicePhase::Waiting {
        "Listening for wake word"
    } else if is_dictating || persistent_mic {
        if is_barge_in {
            "Listening for interruptions"
        } else {
            "Mic active"
        }
    } else if voice_phase == crate::voice::VoicePhase::Starting {
        "Starting mic"
    } else if voice_phase == crate::voice::VoicePhase::Off {
        "Mic off"
    } else {
        "Mic paused"
    };
    let hotkey = if voice_phase == crate::voice::VoicePhase::Waiting {
        "F9 wakes"
    } else if ctrl.settings.wake_word_always_on() && ctrl.speech_pack.ready.load(Ordering::Acquire)
    {
        "F9 returns to standby"
    } else {
        "F9 ends voice"
    };
    let engine_label = format!("{mic} · {hotkey}");
    let single_line_preview = heard.split_whitespace().collect::<Vec<_>>().join(" ");

    div()
        .w_full()
        .max_w(px(780.0))
        .mx_auto()
        .px(px(14.0))
        .py(px(if collapsed { 7.0 } else { 10.0 }))
        .rounded(px(GestuRadius::CARD))
        .bg(argb_to_hsla(palette.surface_container_high))
        .border_1()
        .border_color(argb_alpha(palette.secondary, 0.38))
        .shadow_md()
        .flex()
        .flex_col()
        .gap(px(8.0))
        // Compact single-row control bar (always visible so Stop/Speak/End & status stay 1 click away)
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                // Pulsing frost orb
                .when(!compact, |row| row.child(
                    div()
                        .w(px(if collapsed { 30.0 } else { 34.0 }))
                        .h(px(if collapsed { 30.0 } else { 34.0 }))
                        .flex_shrink_0()
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_alpha(palette.secondary, orb_ring_alpha))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w(px(if collapsed { 22.0 } else { 24.0 }))
                                .h(px(if collapsed { 22.0 } else { 24.0 }))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.secondary_container))
                                .border_1()
                                .border_color(argb_alpha(palette.secondary, 0.55))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(
                                    phase_icon,
                                    px(13.0),
                                    argb_to_hsla(palette.on_secondary_container),
                                )),
                        ),
                ))
                // Clickable status + compact preview row (click to collapse / expand)
                .child(
                    div()
                        .id("voice-card-header-toggle")
                        .cursor_pointer()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .on_click(move |_, _, cx| {
                            let prev = c_toggle_hdr
                                .voice_card_collapsed
                                .load(Ordering::Relaxed);
                            c_toggle_hdr
                                .voice_card_collapsed
                                .store(!prev, Ordering::Relaxed);
                            cx.refresh_windows();
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.secondary_container))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_secondary_container))
                                .child(phase_label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(if collapsed { 12.0 } else { 11.5 }))
                                .text_color(argb_to_hsla(if collapsed {
                                    palette.on_background
                                } else {
                                    palette.on_surface_variant
                                }))
                                .child(if collapsed {
                                    single_line_preview
                                } else {
                                    engine_label.to_string()
                                }),
                        ),
                )
                // 12-bar audio level visual
                .when(!compact, |row| row.child(
                    div()
                        .flex_shrink_0()
                        .h(px(24.0))
                        .px(px(3.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(3.0))
                        .children(bars),
                ))
                // One-click Silence ("Stop") button whenever Jenny is actively speaking a final reply or
                // live narration so you can immediately shut off playback without ending Voice Mode.
                .when(voice_phase == crate::voice::VoicePhase::Speaking, |el| {
                    el.child(
                        div()
                            .id("voice-stop-speaking-btn")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(GestuRadius::PILL))
                            .bg(argb_to_hsla(palette.secondary_container))
                            .border_1()
                            .border_color(argb_alpha(palette.secondary, 0.45))
                            .hover(|s| s.opacity(0.90))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_secondary_container))
                            .on_click(move |_, _, cx| {
                                c_stop_speak.stop_speaking();
                                c_stop_speak.resume_voice_listening();
                                cx.refresh_windows();
                            })
                            .child(icon(
                                IconName::VolumeX,
                                px(13.0),
                                argb_to_hsla(palette.on_secondary_container),
                            ))
                            .when(!compact, |b| b.child("Stop")),
                    )
                })
                // One-click barge-in button while speaking or thinking so you can cut Jenny off and
                // immediately speak your next command or steer the agent.
                .when(
                    matches!(
                        voice_phase,
                        crate::voice::VoicePhase::Speaking | crate::voice::VoicePhase::Thinking
                    ),
                    |el| {
                        el.child(
                            div()
                                .id("voice-interrupt-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.primary_container))
                                .border_1()
                                .border_color(argb_alpha(palette.primary, 0.40))
                                .hover(|s| s.opacity(0.90))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .on_click(move |_, _, cx| {
                                    c_interrupt.interrupt_and_listen();
                                    cx.refresh_windows();
                                })
                                .child(icon(
                                    IconName::Mic,
                                    px(13.0),
                                    argb_to_hsla(palette.on_primary_container),
                                ))
                                .when(!compact, |b| b.child("Speak")),
                        )
                    },
                )
                // End button
                .child(
                    div()
                        .id("voice-end-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.error_container))
                        .border_1()
                        .border_color(argb_alpha(palette.error, 0.40))
                        .hover(|s| s.opacity(0.90))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_error_container))
                        .on_click(move |_, _, cx| {
                            c_end.end_voice_session();
                            cx.refresh_windows();
                        })
                        .child(icon(
                            IconName::Square,
                            px(13.0),
                            argb_to_hsla(palette.on_error_container),
                        ))
                        .child("End"),
                )
                // Collapse / Expand toggle so the user can shrink the voice response box
                // and read along with the full chat output above.
                .child(
                    div()
                        .id("voice-card-collapse-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_highest)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .on_click(move |_, _, cx| {
                            let prev = c_toggle_btn
                                .voice_card_collapsed
                                .load(Ordering::Relaxed);
                            c_toggle_btn
                                .voice_card_collapsed
                                .store(!prev, Ordering::Relaxed);
                            cx.refresh_windows();
                        })
                        .child(icon(
                            if collapsed {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            px(13.0),
                            argb_to_hsla(palette.on_surface_variant),
                        ))
                        .when(!compact, |b| b.child(if collapsed { "Show" } else { "Hide" })),
                ),
        )
        .when(!collapsed, |card| {
            let wake = if hands_free { "“Hey Gestu” to wake · " } else { "" };
            let interrupt = if persistent_mic { "“Hold on” to interrupt · " } else { "" };
            card.child(div().w_full().text_size(px(12.)).line_height(px(17.))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(ctrl.voice_route_summary()))
                .child(div().w_full().text_size(px(12.)).line_height(px(17.))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(format!("{wake}{interrupt}“Stop listening” ends voice · “Stop control” halts PC control")))
        })
        // Expanded spoken transcript (capped at 136px scrollable so it never obscures the chat)
        .when(!collapsed, |card| {
            card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_h(px(if compact { 48. } else { 136. }))
                    .overflow_y_scrollbar()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(line)
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(render_selectable_text(
                        "voice-card-heard-text",
                        heard,
                        palette,
                        &[],
                        false,
                        200_000,
                        None,
                    )),
            )
        })
}

/// Optional short user display name for personalized Horizon greeting.
fn resolve_user_display_name(ctrl: &AppController) -> Option<String> {
    for key in ["user_display_name", "user_name", "display_name"] {
        if let Some(raw) = ctrl.settings.get_string(key) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed.chars().count() <= 24 {
                return Some(trimmed.to_string());
            }
        }
    }
    for mem in ctrl.memory_store.get_all_memories() {
        let k = mem.key.trim().to_ascii_lowercase();
        if matches!(k.as_str(), "user_name" | "display_name" | "name") {
            let v = mem.content.trim();
            if !v.is_empty() && v.chars().count() <= 20 && v.split_whitespace().count() <= 2 {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// The greeting's two lines for the hour (Android `PartOfDay`), optionally personalized.
fn horizon_greeting_for_hour(hour: u32, name: Option<&str>) -> (String, &'static str) {
    match (hour, name) {
        (5..=11, Some(n)) => (
            format!("Good morning, {n}."),
            "A clear sky. Where shall we start?",
        ),
        (5..=11, None) => ("Good morning.".into(), "A clear sky. Where shall we start?"),
        (12..=16, Some(n)) => (
            format!("Good afternoon, {n}."),
            "The day is in full light. What's next?",
        ),
        (12..=16, None) => (
            "Good afternoon.".into(),
            "The day is in full light. What's next?",
        ),
        (17..=21, Some(n)) => (
            format!("Good evening, {n}."),
            "The day is settling. What's next?",
        ),
        (17..=21, None) => ("Good evening.".into(), "The day is settling. What's next?"),
        (_, Some(n)) => (
            format!("Still up, {n}?"),
            "Quiet hours. What's on your mind?",
        ),
        (_, None) => ("Still up?".into(), "Quiet hours. What's on your mind?"),
    }
}

/// The same sunrise, composer and review actions in every color realm.
fn render_horizon_home(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    composer_block: gpui_kit::Div,
    composer: &Entity<TextareaState>,
    window: &mut Window,
) -> impl IntoElement {
    let hour = Local::now().hour();
    let name = resolve_user_display_name(ctrl);
    let setup =
        !cfg!(feature = "project-lab") && !ctrl.voice_mode() && ctrl.chat_setup_issue().is_some();
    let (greeting, line) = if setup {
        (
            "Choose how to run Gestu".to_owned(),
            "You can change this choice at any time.",
        )
    } else if ctrl.voice_mode() {
        let title = if let Some(sel) = ctrl.active_sherpa_selection() {
            format!("Voice chat with {}", sel.short_label())
        } else {
            "Voice chat".to_string()
        };
        (title, "Pause to send. Say “stop listening” to end.")
    } else {
        horizon_greeting_for_hour(hour, name.as_deref())
    };
    let frame = crate::ui::horizon::scene_frame(palette);
    if frame.animating {
        window.request_animation_frame();
    }
    let height = f32::from(window.bounds().size.height);
    let small = height < 530. || f32::from(window.bounds().size.width) < 500.;
    let compact = height < 820.0;
    let width = (if small {
        104.0_f32
    } else if compact {
        202.0_f32
    } else {
        258.0_f32
    })
    .min(crate::ui::horizon::SCENE_MAX_WIDTH);
    div()
        .id("horizon-home")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .items_center()
        .px(px(if small { 2. } else { 22. }))
        .child(div().flex_1().min_h(px(10.0)))
        .child(
            div()
                .w_full()
                .max_w(px(760.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .when(height >= 410., |el| {
                    el.child(
                        div()
                            .relative()
                            .children(frame.preload.into_iter().map(|f| {
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size(px(2.0))
                                    .opacity(0.0)
                                    .child(img(ImageSource::Image(f)).size(px(2.0)))
                            }))
                            .child(
                                img(ImageSource::Image(frame.image))
                                    .w(px(width))
                                    .h(px(width * crate::ui::horizon::scene_aspect()))
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                })
                .child(
                    div()
                        .pt(px(9.0))
                        .text_size(px(if small {
                            19.
                        } else if compact {
                            26.0
                        } else {
                            30.0
                        }))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(greeting),
                )
                .when(height >= 460., |el| {
                    el.child(
                        div()
                            .pt(px(4.0))
                            .text_size(px(15.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(line),
                    )
                })
                .when(setup, |el| {
                    el.child(crate::ui::home::setup_choices(ctrl, palette))
                })
                .when(!setup, |el| {
                    el.child(
                        div()
                            .w_full()
                            .pt(px(if small {
                                6.
                            } else if compact {
                                16.0
                            } else {
                                23.0
                            }))
                            .pb(px(8.0))
                            .child(composer_block),
                    )
                    .child(crate::ui::home::content(ctrl, palette, composer))
                }),
        )
        .child(div().flex_1().min_h(px(25.0)))
}
/// S23: depth suffix for Chat approval banners when more than the head is
/// queued on the same gate (the banner shows only the head; #2..n wait behind it).
pub fn approval_depth_suffix(pending: usize) -> String {
    if pending > 1 {
        format!(" (+{} more waiting)", pending - 1)
    } else {
        String::new()
    }
}

/// S12: numbered plan steps for the plan banner detail (max 8 + …).
fn format_plan_steps(steps: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    for (i, s) in steps.iter().take(8).enumerate() {
        let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let shown: String = one_line.chars().take(160).collect();
        out.push(format!("{}. {shown}", i + 1));
    }
    if steps.len() > 8 {
        out.push("…".into());
    }
    out.join("\n")
}

fn approval_banner(
    id_prefix: &'static str,
    palette: &GestuPalette,
    title: &str,
    detail: &str,
    on_allow: impl Fn() + 'static,
    on_deny: impl Fn() + 'static,
) -> impl IntoElement {
    approval_banner_with_edit(id_prefix, palette, title, detail, on_allow, on_deny, None)
}

fn approval_banner_with_edit(
    id_prefix: &'static str,
    palette: &GestuPalette,
    title: &str,
    detail: &str,
    on_allow: impl Fn() + 'static,
    on_deny: impl Fn() + 'static,
    extra_button: Option<gpui_kit::AnyElement>,
) -> impl IntoElement {
    div()
        .w_full()
        .max_w(px(780.0))
        .mx_auto()
        .px(px(24.0))
        .pt(px(12.0))
        .child(
            div()
                .w_full()
                .p(px(14.0))
                .rounded(px(GestuRadius::CARD))
                .border_1()
                .border_color(argb_alpha(palette.primary, 0.45))
                .bg(argb_to_hsla(palette.primary_container))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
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
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child(title.to_string()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-review")))
                                .w_full()
                                .max_h(px(200.0))
                                .overflow_y_scroll()
                                .whitespace_normal()
                                .text_size(px(12.5))
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child(detail.to_string()),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-allow")))
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_to_hsla(palette.primary))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary))
                                .on_click(move |_, _, cx| {
                                    on_allow();
                                    cx.refresh_windows();
                                })
                                .child("Allow"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-deny")))
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_to_hsla(palette.error_container))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_error_container))
                                .on_click(move |_, _, cx| {
                                    on_deny();
                                    cx.refresh_windows();
                                })
                                .child("Deny"),
                        )
                        .when_some(extra_button, |el, btn| el.child(btn)),
                ),
        )
}

/// Vertical 2px gold-to-frost ledger rail for assistant replies.
fn assistant_ledger_rail(palette: &GestuPalette, is_error: bool) -> gpui_kit::Div {
    if is_error {
        div()
            .w(px(GestuStroke::LEDGER))
            .flex_shrink_0()
            .rounded(px(GestuRadius::PILL))
            .bg(argb_alpha(palette.error, 0.72))
    } else {
        div()
            .w(px(GestuStroke::LEDGER))
            .flex_shrink_0()
            .rounded(px(GestuRadius::PILL))
            .bg(linear_gradient(
                180.0,
                linear_color_stop(argb_alpha(palette.primary, 0.72), 0.0),
                linear_color_stop(argb_alpha(palette.secondary, 0.35), 1.0),
            ))
    }
}

/// True for messages belonging to an intermediate agent work sequence (pure tool-calling
/// assistant thinking steps and their `ChatRole::Tool` results). Consolidating these prevents
/// interleaved thinking models (e.g. DeepSeek-V4.1-Flash-1214) from spamming alternating
/// `Thought · 60 words` + `Tools · 1 call` blocks down the transcript on every tool iteration.
pub(crate) fn is_agent_work_message(msg: &ChatMessage) -> bool {
    msg.role == ChatRole::Tool
        || (is_intermediate_tool_turn(msg)
            && !msg.status_note
            && msg.fallback_service_name.is_none())
}

/// Groups a contiguous intermediate agent work sequence (`[intermediate Assistant | Tool]+`) into
/// one sleek collapsible 34px ribbon, expanding into a chronological step-by-step ledger of
/// interleaved thoughts and tool runs.
#[allow(clippy::too_many_arguments)]
fn render_agent_steps_ribbon(
    step_msgs: &[ChatMessage],
    ribbon_key: String,
    expanded: bool,
    show_tool_runs: bool,
    show_thinking: bool,
    palette: &GestuPalette,
    base_dirs: &[PathBuf],
    doc_order: &mut u64,
    on_toggle: Arc<dyn Fn(String) + 'static>,
    on_file_ctx: FileContextMenuCallback,
) -> Option<gpui_kit::AnyElement> {
    let sem = GestuSemantics::for_palette(palette);
    let line = hairline(palette);

    let mut tool_count: usize = 0;
    let mut thought_count: usize = 0;
    let mut total_thought_words: usize = 0;
    let mut names: Vec<String> = Vec::new();
    let mut total_ms: i64 = 0;
    let mut any_error = false;
    let mut any_pending = false;

    for m in step_msgs {
        if m.pending {
            any_pending = true;
        }
        match m.role {
            ChatRole::Tool => {
                tool_count += 1;
                if let Some((_, tool_name, content, dur)) = m.tool_result() {
                    let n = tool_name.as_deref().unwrap_or("tool").to_string();
                    if !names.contains(&n) {
                        names.push(n);
                    }
                    if let Some(d) = dur {
                        total_ms += d.max(0);
                    }
                    if tool_output_is_error(content) {
                        any_error = true;
                    }
                }
            }
            ChatRole::Assistant => {
                if let Some(r) = m.reasoning()
                    && !r.trim().is_empty()
                {
                    thought_count += 1;
                    total_thought_words += r.split_whitespace().count();
                }
                if let Some(s) = &m.stat
                    && s.duration_ms > 0
                {
                    total_ms += s.duration_ms;
                }
            }
            ChatRole::User => {}
        }
    }

    let visible_tools = show_tool_runs && tool_count > 0;
    let visible_thoughts = show_thinking && thought_count > 0;
    if !visible_tools && !visible_thoughts {
        return None;
    }

    let dot_col = if any_pending {
        palette.primary
    } else if any_error {
        palette.error
    } else if visible_tools {
        sem.status_ok
    } else {
        palette.primary
    };

    let preview_names = if names.is_empty() {
        "tool".to_string()
    } else if names.len() <= 2 {
        names.join(", ")
    } else {
        format!("{}, {} +{}", names[0], names[1], names.len() - 2)
    };
    let dur_suffix = if total_ms > 0 {
        format!(" · {}", format_duration_ms(total_ms))
    } else {
        String::new()
    };
    let summary = match (visible_tools, visible_thoughts) {
        (true, true) => {
            let calls_lbl = if tool_count == 1 {
                "1 call".to_string()
            } else {
                format!("{tool_count} calls")
            };
            let thoughts_lbl = if thought_count == 1 {
                "1 thought".to_string()
            } else {
                format!("{thought_count} thoughts")
            };
            format!("Worked · {calls_lbl} · {thoughts_lbl} ({preview_names}){dur_suffix}")
        }
        (true, false) => {
            if tool_count == 1 {
                format!("Tools · 1 call ({preview_names}){dur_suffix}")
            } else {
                format!("Tools · {tool_count} calls ({preview_names}){dur_suffix}")
            }
        }
        (false, true) => {
            if thought_count == 1 {
                format!("Thought · {total_thought_words} words{dur_suffix}")
            } else {
                format!("Thought · {thought_count} steps · {total_thought_words} words{dur_suffix}")
            }
        }
        (false, false) => unreachable!(),
    };

    let lead_icon = if visible_tools {
        IconName::Wrench
    } else {
        IconName::Sparkles
    };
    let toggle_key = ribbon_key.clone();

    Some(
        div()
            .w_full()
            .max_w(px(720.0))
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div().w_full().min_w_0().flex().flex_row().child(
                    div()
                        .id(SharedString::from(format!("tools-ribbon-{ribbon_key}")))
                        .cursor_pointer()
                        .max_w_full()
                        .min_w_0()
                        .h(px(34.0))
                        .px(px(12.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(if expanded {
                            argb_alpha(palette.secondary, 0.45)
                        } else {
                            argb_to_hsla(palette.outline_variant)
                        })
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .on_click(move |_, _, cx| {
                            on_toggle(toggle_key.clone());
                            cx.refresh_windows();
                        })
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .flex_shrink_0()
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(dot_col)),
                        )
                        .child(icon(
                            lead_icon,
                            px(13.5),
                            argb_to_hsla(if visible_tools {
                                palette.on_surface_variant
                            } else {
                                palette.primary
                            }),
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .flex_shrink_1()
                                .truncate()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(summary),
                        )
                        .child(icon(
                            if expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            px(13.5),
                            argb_to_hsla(palette.on_surface_variant),
                        )),
                ),
            )
            .when(expanded, |col| {
                let mut cards = div()
                    .w_full()
                    .min_w_0()
                    .pl(px(10.0))
                    .border_l_2()
                    .border_color(argb_alpha(palette.outline_variant, 0.8))
                    .flex()
                    .flex_col()
                    .gap(px(8.0));
                let mut thought_step: usize = 0;
                for (s_idx, m) in step_msgs.iter().enumerate() {
                    if m.role == ChatRole::Assistant {
                        if !show_thinking {
                            continue;
                        }
                        let Some(r) = m.reasoning().filter(|s| !s.trim().is_empty()) else {
                            continue;
                        };
                        thought_step += 1;
                        let words = r.split_whitespace().count();
                        let dur_label = m
                            .stat
                            .as_ref()
                            .map(|s| s.duration_ms)
                            .filter(|&d| d > 0)
                            .map(format_duration_ms);
                        let step_title = if thought_count > 1 {
                            format!("Step {thought_step} · Thought · {words} words")
                        } else {
                            format!("Thought · {words} words")
                        };
                        let reas_order = *doc_order;
                        *doc_order = doc_order.saturating_add(1);
                        cards = cards.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p(px(10.0))
                                .rounded(px(GestuRadius::CHIP))
                                .border_1()
                                .border_color(argb_alpha(palette.primary, 0.24))
                                .bg(argb_alpha(palette.primary, 0.05))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(icon(
                                                    IconName::Sparkles,
                                                    px(12.5),
                                                    argb_to_hsla(palette.primary),
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(argb_to_hsla(palette.primary))
                                                        .child(step_title),
                                                ),
                                        )
                                        .when_some(dur_label, |row, d| {
                                            row.child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(GestuRadius::SNUG))
                                                    .bg(argb_to_hsla(palette.surface_container))
                                                    .font_family("JetBrains Mono")
                                                    .text_size(px(10.5))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(d),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_size(px(12.0))
                                        .line_height(px(18.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(render_selectable_text(
                                            format!("step-reas-{}-{s_idx}", m.id),
                                            r,
                                            palette,
                                            base_dirs,
                                            false,
                                            reas_order,
                                            Some(on_file_ctx.clone()),
                                        )),
                                ),
                        );
                        continue;
                    }
                    if m.role != ChatRole::Tool || !show_tool_runs {
                        continue;
                    }
                    let (_, tool_name, content, dur) =
                        m.tool_result().unwrap_or((&None, &None, "", None));
                    let name = tool_name.as_deref().unwrap_or("tool").to_string();
                    let is_err = tool_output_is_error(content);
                    let dur_text = dur.map(format_duration_ms).unwrap_or_else(|| "—".into());
                    let preview = humanize_tool_output(content);
                    let preview_order = *doc_order;
                    *doc_order = doc_order.saturating_add(1);
                    let preview_el = (!preview.is_empty()).then(|| {
                        render_selectable_text(
                            format!("tool-preview-{}-{s_idx}", m.id),
                            preview.clone(),
                            palette,
                            base_dirs,
                            true,
                            preview_order,
                            Some(on_file_ctx.clone()),
                        )
                    });

                    cards = cards.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .p(px(12.0))
                            .rounded(px(GestuRadius::CHIP))
                            .border_1()
                            .border_color(if is_err {
                                argb_alpha(palette.error, 0.42)
                            } else {
                                line
                            })
                            .bg(argb_to_hsla(palette.surface_container_low))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(7.0))
                                            .child(
                                                div()
                                                    .w(px(6.5))
                                                    .h(px(6.5))
                                                    .rounded(px(GestuRadius::PILL))
                                                    .bg(argb_to_hsla(if is_err {
                                                        palette.error
                                                    } else {
                                                        sem.status_ok
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .font_family("JetBrains Mono")
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(palette.on_background))
                                                    .child(name),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(GestuRadius::SNUG))
                                            .bg(argb_to_hsla(palette.surface_container))
                                            .font_family("JetBrains Mono")
                                            .text_size(px(10.5))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(dur_text),
                                    ),
                            )
                            .when_some(preview_el, |card, el| {
                                card.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .p(px(9.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .bg(argb_to_hsla(palette.surface_container_lowest))
                                        .font_family("JetBrains Mono")
                                        .text_size(px(11.5))
                                        .line_height(px(17.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(el),
                                )
                            }),
                    );
                }
                col.child(cards)
            })
            .into_any_element(),
    )
}

fn tool_output_is_error(content: &str) -> bool {
    let t = content.trim();
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(t) {
        if val.get("ok") == Some(&serde_json::Value::Bool(false)) {
            return true;
        }
        if val.get("error").is_some_and(|e| !e.is_null()) {
            return true;
        }
    }
    t.starts_with("Error:") || t.starts_with("Failed:")
}

fn humanize_tool_output(content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(obj) = val.as_object()
    {
        if let Some(err) = obj.get("error").and_then(|v| v.as_str()) {
            return format!("Error: {err}");
        }
        if let Some(summary) = obj
            .get("summary")
            .or_else(|| obj.get("message"))
            .or_else(|| obj.get("output"))
            .and_then(|v| v.as_str())
        {
            let head: String = summary.chars().take(420).collect();
            return if summary.chars().count() > 420 {
                format!("{head}…")
            } else {
                head
            };
        }
        if let Ok(pretty) = serde_json::to_string_pretty(&val) {
            let head: String = pretty.chars().take(420).collect();
            return if pretty.chars().count() > 420 {
                format!("{head}…")
            } else {
                head
            };
        }
    }
    let head: String = trimmed.chars().take(420).collect();
    if trimmed.chars().count() > 420 {
        format!("{head}…")
    } else {
        head
    }
}

fn format_duration_ms(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn format_hh_mm(epoch_ms: i64) -> Option<String> {
    if epoch_ms <= 0 {
        return None;
    }
    DateTime::from_timestamp_millis(epoch_ms).map(|dt| {
        let local: DateTime<Local> = dt.into();
        local.format("%H:%M").to_string()
    })
}

#[allow(clippy::too_many_arguments)]
fn render_message_bubble(
    ctrl: &Arc<AppController>,
    msg_index: usize,
    msg: &ChatMessage,
    palette: &GestuPalette,
    compact_actions: bool,
    reasoning_expanded: bool,
    show_thinking: bool,
    show_stats: bool,
    is_speaking: bool,
    extra_telemetry: Option<&crate::state::TelemetrySnapshot>,
    editing_message: Option<&(usize, Entity<InputState>)>,
    base_dirs: &[PathBuf],
    doc_order: &mut u64,
    callbacks: &ChatCallbacks,
    dui_ctx: &mut DynamicUiContext<'_>,
) -> gpui_kit::AnyElement {
    let is_user = msg.role == ChatRole::User;
    let line = hairline(palette);
    let msg_text = msg.text();
    let msg_id = msg.id.clone();

    if is_user {
        if let Some((edit_idx, edit_input)) = editing_message
            && *edit_idx == msg_index
        {
            let on_commit = callbacks.on_commit_edit.clone();
            let on_cancel = callbacks.on_cancel_edit.clone();
            return div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .justify_end()
                .child(
                    div()
                        .w_full()
                        .max_w(px(600.0))
                        .p(px(14.0))
                        .rounded(px(GestuRadius::CARD))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(argb_to_hsla(palette.secondary))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Edit message (replaces replies below)"),
                        )
                        .child(Input::new(edit_input).appearance(false).bordered(false))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id("edit-msg-cancel")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                                        .on_click(move |_, _, cx| on_cancel(cx))
                                        .child("Cancel"),
                                )
                                .child(
                                    div()
                                        .id("edit-msg-save")
                                        .cursor_pointer()
                                        .px(px(12.0))
                                        .py(px(5.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .bg(argb_to_hsla(palette.primary))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_primary))
                                        .on_click(move |_, _, cx| on_commit(cx))
                                        .child("Save & Resend"),
                                ),
                        ),
                )
                .into_any_element();
        }

        let att_thumbs: Vec<(String, Option<String>, Option<Arc<gpui_kit::Image>>)> = msg
            .attachments
            .iter()
            .map(|a| {
                (
                    a.file_name.clone().unwrap_or_else(|| a.mime_type.clone()),
                    a.uri.clone(),
                    ctrl.gpui_image_for_attachment(a),
                )
            })
            .collect();

        let copy_text = msg_text.clone();
        let edit_text = msg_text.clone();
        let ctx_text = msg_text.clone();
        let ctx_id = msg_id.clone();
        let on_edit = callbacks.on_start_edit.clone();
        let on_ctx = callbacks.on_open_context_menu.clone();
        let on_file_ctx = callbacks.on_open_file_context_menu.clone();
        let ctrl_branch = ctrl.clone();
        let user_text_order = *doc_order;
        *doc_order = doc_order.saturating_add(1);
        let user_text_el = render_selectable_text(
            format!("user-msg-txt-{msg_id}"),
            msg_text,
            palette,
            base_dirs,
            false,
            user_text_order,
            Some(on_file_ctx.clone()),
        );

        return div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(5.0))
            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                on_ctx(
                    ev.position,
                    msg_index,
                    ctx_id.clone(),
                    ChatRole::User,
                    ctx_text.clone(),
                    false,
                    window,
                    cx,
                );
            })
            .when(!att_thumbs.is_empty(), |el| {
                let mut row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(6.0));
                for (a_idx, (lbl, att_uri, maybe_img)) in att_thumbs.into_iter().enumerate() {
                    let on_file_ctx_att = on_file_ctx.clone();
                    if let Some(img_h) = maybe_img {
                        let prev_cb = callbacks.on_open_image_preview.clone();
                        let prev_img = Arc::clone(&img_h);
                        let prev_lbl = lbl.clone();
                        row = row.child(
                            div()
                                .id(SharedString::from(format!("msg-img-{msg_id}-{a_idx}")))
                                .cursor_pointer()
                                .w(px(120.0))
                                .h(px(120.0))
                                .rounded(px(GestuRadius::CHIP))
                                .border_1()
                                .border_color(line)
                                .overflow_hidden()
                                .when_some(att_uri, |el, uri| {
                                    el.on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                        cx.stop_propagation();
                                        on_file_ctx_att(
                                            ev.position,
                                            PathBuf::from(&uri),
                                            window,
                                            cx,
                                        );
                                    })
                                })
                                .on_click(move |_, _, cx| {
                                    prev_cb(prev_lbl.clone(), Arc::clone(&prev_img), cx);
                                })
                                .child(
                                    img(ImageSource::Image(img_h))
                                        .size_full()
                                        .object_fit(ObjectFit::Cover),
                                ),
                        );
                    } else {
                        row = row.child(
                            div()
                                .id(SharedString::from(format!("msg-att-{msg_id}-{a_idx}")))
                                .when(att_uri.is_some(), |el| el.cursor_pointer())
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .when_some(att_uri, |el, uri| {
                                    let open_uri = uri.clone();
                                    el.on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                        cx.stop_propagation();
                                        on_file_ctx_att(
                                            ev.position,
                                            PathBuf::from(&uri),
                                            window,
                                            cx,
                                        );
                                    })
                                    .on_click(
                                        move |_, _, _| {
                                            let _ = open_path_default(&open_uri);
                                        },
                                    )
                                })
                                .child(lbl),
                        );
                    }
                }
                el.child(row)
            })
            // CRITICAL two-tone fix: User bubble uses FROST (secondary_container + secondary@38% border)
            .child(
                div()
                    .max_w(px(580.0))
                    .min_w_0()
                    .px(px(16.0))
                    .py(px(11.0))
                    .rounded(px(GestuRadius::BUBBLE))
                    .rounded_br(px(GestuRadius::BUBBLE_TAIL))
                    .bg(argb_to_hsla(palette.secondary_container))
                    .border_1()
                    .border_color(argb_alpha(palette.secondary, 0.38))
                    .text_size(px(14.5))
                    .line_height(px(22.0))
                    .text_color(argb_to_hsla(palette.on_secondary_container))
                    .child(user_text_el),
            )
            // Quiet icon action strip
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .when_some(format_hh_mm(msg.timestamp_epoch_ms), |row, ts| {
                        row.child(
                            div()
                                .pr(px(4.0))
                                .font_family("JetBrains Mono")
                                .text_size(px(10.5))
                                .text_color(argb_alpha(palette.on_surface_variant, 0.58))
                                .child(ts),
                        )
                    })
                    .child(msg_icon_action_btn(
                        SharedString::from(format!("act-copy-{msg_id}")),
                        IconName::Copy,
                        "Copy",
                        palette,
                        move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        },
                    ))
                    .child(msg_icon_action_btn(
                        SharedString::from(format!("act-edit-{msg_id}")),
                        IconName::Pencil,
                        "Edit",
                        palette,
                        move |window, cx| {
                            on_edit(msg_index, edit_text.clone(), window, cx);
                        },
                    ))
                    .child(msg_icon_action_btn(
                        SharedString::from(format!("act-branch-{msg_id}")),
                        IconName::GitBranch,
                        "Branch",
                        palette,
                        move |_, cx| {
                            ctrl_branch.branch_conversation_from(msg_index);
                            cx.refresh_windows();
                        },
                    )),
            )
            .into_any_element();
    }

    // Assistant message
    let reasoning_text = if show_thinking { msg.reasoning() } else { None };
    let lower_text = msg_text.to_ascii_lowercase();
    let is_model_unconfigured = lower_text.contains("no model")
        || lower_text.contains("no service")
        || lower_text.contains("not configured")
        || lower_text.contains("choose a model")
        || lower_text.contains("configure a");
    let is_error = msg.status_note || msg_text.starts_with("Error:") || is_model_unconfigured;
    let version_info = ctrl.message_version_info(msg_index);
    let telemetry_line = if show_stats {
        format_telemetry_line(msg, extra_telemetry)
    } else {
        format_hh_mm(msg.timestamp_epoch_ms)
    };

    let on_toggle_reas = callbacks.on_toggle_reasoning.clone();
    let on_ctx = callbacks.on_open_context_menu.clone();
    let copy_text = msg_text.clone();
    let speak_text = msg_text.clone();
    let speak_id = msg_id.clone();
    let ctx_text = msg_text.clone();
    let ctx_id = msg_id.clone();
    let ctrl_speak = ctrl.clone();
    let ctrl_regen = ctrl.clone();
    let ctrl_retry = ctrl.clone();
    let ctrl_branch = ctrl.clone();
    let ctrl_vprev = ctrl.clone();
    let ctrl_vnext = ctrl.clone();
    let ctrl_pick_model = ctrl.clone();
    let ctrl_open_settings = ctrl.clone();
    let ctrl_err_retry = ctrl.clone();

    let reasoning_duration_secs = msg
        .stat
        .as_ref()
        .map(|s| s.duration_ms)
        .filter(|&d| d > 0)
        .map(|d| d as f64 / 1000.0);

    // Structured error card for provider / no-model errors (fixes baseline defect #4)
    if is_error {
        let err_order = *doc_order;
        *doc_order = doc_order.saturating_add(1);
        let err_text_el = render_selectable_text(
            format!("err-msg-txt-{msg_id}"),
            msg_text,
            palette,
            base_dirs,
            false,
            err_order,
            Some(callbacks.on_open_file_context_menu.clone()),
        );
        return div()
            .w_full()
            .max_w(px(720.0))
            .min_w_0()
            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                on_ctx(
                    ev.position,
                    msg_index,
                    ctx_id.clone(),
                    ChatRole::Assistant,
                    ctx_text.clone(),
                    true,
                    window,
                    cx,
                );
            })
            .child(
                div()
                    .w_full()
                    .p(px(16.0))
                    .rounded(px(GestuRadius::CARD))
                    .bg(argb_alpha(palette.error_container, 0.55))
                    .border_1()
                    .border_color(argb_alpha(palette.error, 0.45))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w(px(32.0))
                                    .h(px(32.0))
                                    .flex_shrink_0()
                                    .rounded(px(10.0))
                                    .bg(argb_alpha(palette.error, 0.16))
                                    .border_1()
                                    .border_color(argb_alpha(palette.error, 0.32))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(
                                        IconName::TriangleAlert,
                                        px(16.0),
                                        argb_to_hsla(palette.error),
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_error_container))
                                    .child(if is_model_unconfigured {
                                        "No model service configured"
                                    } else {
                                        "Couldn't complete reply"
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(19.5))
                            .text_color(argb_to_hsla(palette.on_error_container))
                            .child(err_text_el),
                    )
                    .child(
                        div()
                            .pt(px(2.0))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!("err-choose-model-{msg_id}")))
                                    .cursor_pointer()
                                    .px(px(13.0))
                                    .py(px(6.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .bg(argb_to_hsla(palette.primary))
                                    .hover(|s| s.opacity(0.90))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary))
                                    .on_click(move |_, _, cx| {
                                        ctrl_pick_model
                                            .set_composer_menu(Some(ComposerMenu::Model));
                                        cx.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::Sparkles,
                                        px(13.0),
                                        argb_to_hsla(palette.on_primary),
                                    ))
                                    .child("Choose a model"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("err-open-settings-{msg_id}")))
                                    .cursor_pointer()
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .border_1()
                                    .border_color(argb_to_hsla(palette.outline_variant))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .on_click(move |_, _, cx| {
                                        let target_sec = if ctrl_open_settings.active_is_local() {
                                            SettingsSection::LocalAi
                                        } else {
                                            SettingsSection::Services
                                        };
                                        *write_recover(
                                            &ctrl_open_settings.active_settings_section,
                                        ) = target_sec;
                                        *write_recover(&ctrl_open_settings.active_route) =
                                            AppRoute::Settings;
                                        cx.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::Settings2,
                                        px(13.0),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child("Open Settings"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("act-retry-{msg_id}")))
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(6.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .border_1()
                                    .border_color(argb_to_hsla(palette.outline_variant))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(12.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .on_click(move |_, _, cx| {
                                        ctrl_err_retry.retry_failed_message(msg_index);
                                        cx.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::RotateCcw,
                                        px(12.5),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child("Retry"),
                            ),
                    ),
            )
            .into_any_element();
    }

    // Standard Assistant Reply with 2px Ledger Rail, capped at 720px, no repetitive "Gestu" label
    let _ = ctrl_retry;
    let is_tool_call_only = is_intermediate_tool_turn(msg);
    let has_visible_text = !msg_text.trim().is_empty();
    if is_tool_call_only && reasoning_text.is_none() && msg.fallback_service_name.is_none() {
        return div().into_any_element();
    }
    let reasoning_order = *doc_order;
    if reasoning_text.is_some() && reasoning_expanded {
        *doc_order = doc_order.saturating_add(1);
    }
    let md_el = has_visible_text.then(|| {
        let md_opts = MarkdownRenderOptions {
            base_dirs: base_dirs.to_vec(),
            on_file_context_menu: Some(callbacks.on_open_file_context_menu.clone()),
            doc_order_start: *doc_order,
        };
        let (el, next_order) =
            render_markdown_with_options(&msg_text, palette, &msg.id, Some(dui_ctx), &md_opts);
        *doc_order = next_order;
        el
    });
    let on_file_ctx_asst = callbacks.on_open_file_context_menu.clone();
    div()
        .w_full()
        .max_w(px(720.0))
        .min_w_0()
        .flex()
        .flex_row()
        .items_stretch()
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            on_ctx(
                ev.position,
                msg_index,
                ctx_id.clone(),
                ChatRole::Assistant,
                ctx_text.clone(),
                false,
                window,
                cx,
            );
        })
        .child(assistant_ledger_rail(palette, false))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pl(px(GestuSpacing::MD))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .when_some(msg.fallback_service_name.clone(), |el, fb| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(icon(
                                IconName::Info,
                                px(12.0),
                                argb_to_hsla(palette.on_surface_variant),
                            ))
                            .child(format!("Fallback: {fb}")),
                    )
                })
                // Polished settled thinking pill
                .when_some(reasoning_text, |el, r| {
                    let toggle_id = SharedString::from(format!("reas-{}", msg.id));
                    let mid = msg_id.clone();
                    let words = r.split_whitespace().count();
                    let label = match reasoning_duration_secs {
                        Some(secs) if secs >= 0.5 => {
                            format!("Thought for {secs:.1}s · {words} words")
                        }
                        _ => format!("Thought · {words} words"),
                    };
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div().flex().flex_row().child(
                                    div()
                                        .id(toggle_id)
                                        .cursor_pointer()
                                        .px(px(11.0))
                                        .py(px(5.0))
                                        .rounded(px(GestuRadius::CHIP))
                                        .bg(argb_alpha(palette.primary, 0.08))
                                        .border_1()
                                        .border_color(argb_alpha(palette.primary, 0.24))
                                        .hover(|s| s.bg(argb_alpha(palette.primary, 0.14)))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .on_click(move |_, _, cx| {
                                            on_toggle_reas(mid.clone());
                                            cx.refresh_windows();
                                        })
                                        .child(icon(
                                            IconName::Sparkles,
                                            px(13.5),
                                            argb_to_hsla(palette.primary),
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(argb_to_hsla(palette.primary))
                                                .child(label),
                                        )
                                        .child(icon(
                                            if reasoning_expanded {
                                                IconName::ChevronUp
                                            } else {
                                                IconName::ChevronDown
                                            },
                                            px(13.0),
                                            argb_to_hsla(palette.on_surface_variant),
                                        )),
                                ),
                            )
                            .when(reasoning_expanded, |inner| {
                                inner.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .pl(px(12.0))
                                        .py(px(6.0))
                                        .border_l_2()
                                        .border_color(argb_alpha(palette.primary, 0.35))
                                        .text_size(px(12.5))
                                        .line_height(px(19.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(render_selectable_text(
                                            format!("reas-txt-{}", msg.id),
                                            r,
                                            palette,
                                            base_dirs,
                                            false,
                                            reasoning_order,
                                            Some(on_file_ctx_asst.clone()),
                                        )),
                                )
                            }),
                    )
                })
                .when_some(md_el, |el, md| el.child(md))
                // Created Files Cards
                .when(!msg.created_files.is_empty(), |el| {
                    let mut row = div().w_full().flex().flex_row().flex_wrap().gap(px(8.0));
                    for (fi, cf) in msg.created_files.iter().enumerate() {
                        row = row.child(render_created_file_card(
                            &format!("{msg_id}-cf-{fi}"),
                            cf,
                            palette,
                            on_file_ctx_asst.clone(),
                        ));
                    }
                    el.child(row)
                })
                // Quiet Footer: Hidden on intermediate tool-call-only assistant turns
                .when(!is_tool_call_only, |el| {
                    el.child(
                        div()
                            .w_full()
                            .pt(px(2.0))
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
                                    .gap(px(2.0))
                                    .flex_wrap()
                                    .min_w_0()
                                    .child(msg_icon_action_btn(
                                        SharedString::from(format!("act-copy-{msg_id}")),
                                        IconName::Copy,
                                        "Copy",
                                        palette,
                                        move |_, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                        },
                                    ))
                                    .child(msg_icon_action_btn(
                                        SharedString::from(format!("act-speak-{msg_id}")),
                                        if is_speaking {
                                            IconName::VolumeX
                                        } else {
                                            IconName::Volume2
                                        },
                                        if is_speaking { "Stop" } else { "Speak" },
                                        palette,
                                        move |_, cx| {
                                            if is_speaking {
                                                ctrl_speak.stop_speaking();
                                                ctrl_speak.resume_voice_listening();
                                            } else {
                                                ctrl_speak.speak_message(
                                                    speak_id.clone(),
                                                    speak_text.clone(),
                                                );
                                            }
                                            cx.refresh_windows();
                                        },
                                    ))
                                    .child(super::composer::reply_actions(
                                        ctrl,
                                        palette,
                                        msg_index,
                                        compact_actions,
                                        msg_icon_action_btn(
                                            SharedString::from(format!("act-regen-{msg_id}")),
                                            IconName::RefreshCw,
                                            "Regenerate",
                                            palette,
                                            move |_, cx| {
                                                ctrl_regen.set_composer_menu(None);
                                                ctrl_regen.regenerate_assistant_message(msg_index);
                                                cx.refresh_windows();
                                            },
                                        ),
                                        msg_icon_action_btn(
                                            SharedString::from(format!("act-branch-{msg_id}")),
                                            IconName::GitBranch,
                                            "Branch",
                                            palette,
                                            move |_, cx| {
                                                ctrl_branch.set_composer_menu(None);
                                                ctrl_branch.branch_conversation_from(msg_index);
                                                cx.refresh_windows();
                                            },
                                        ),
                                    ))
                                    .when_some(version_info, |el, (active, total)| {
                                        el.child(
                                            div()
                                                .ml(px(4.0))
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(GestuRadius::SNUG))
                                                .bg(argb_to_hsla(palette.surface_container))
                                                .border_1()
                                                .border_color(line)
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "ver-prev-{msg_id}"
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(2.0))
                                                        .on_click(move |_, _, cx| {
                                                            ctrl_vprev.switch_message_version(
                                                                msg_index, -1,
                                                            );
                                                            cx.refresh_windows();
                                                        })
                                                        .child(icon(
                                                            IconName::ChevronLeft,
                                                            px(12.0),
                                                            argb_to_hsla(
                                                                palette.on_surface_variant,
                                                            ),
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .font_family("JetBrains Mono")
                                                        .text_size(px(10.5))
                                                        .text_color(argb_to_hsla(
                                                            palette.on_surface_variant,
                                                        ))
                                                        .child(format!("{active}/{total}")),
                                                )
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "ver-next-{msg_id}"
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(2.0))
                                                        .on_click(move |_, _, cx| {
                                                            ctrl_vnext.switch_message_version(
                                                                msg_index, 1,
                                                            );
                                                            cx.refresh_windows();
                                                        })
                                                        .child(icon(
                                                            IconName::ChevronRight,
                                                            px(12.0),
                                                            argb_to_hsla(
                                                                palette.on_surface_variant,
                                                            ),
                                                        )),
                                                ),
                                        )
                                    }),
                            )
                            .when_some(telemetry_line, |el, tel| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .max_w_full()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(10.5))
                                        .text_color(argb_alpha(palette.on_surface_variant, 0.72))
                                        .child(tel),
                                )
                            }),
                    )
                }),
        )
        .into_any_element()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ChatResponsiveLayout {
    pub header_show_theme: bool,
    pub header_show_today: bool,
    pub header_show_status_pills: bool,
    pub header_model_max_w: f32,
    pub composer_show_voice_label: bool,
    pub composer_show_thinking: bool,
    pub composer_show_memory_chip: bool,
    pub composer_show_turbo_chip: bool,
    pub composer_compact_chips: bool,
    pub composer_model_max_w: f32,
    pub composer_show_overflow: bool,
}

impl ChatResponsiveLayout {
    pub(crate) fn for_width(content_width_px: f32) -> Self {
        let header_show_theme = content_width_px >= 720.0;
        let header_show_today = content_width_px >= 520.0;
        let header_show_status_pills = content_width_px >= 880.0;
        let header_model_max_w = (content_width_px - 350.0).clamp(56.0, 232.0);

        let composer_show_voice_label = content_width_px >= 470.0;
        let composer_show_thinking = content_width_px >= 640.0;
        let composer_show_memory_chip = content_width_px >= 560.0;
        let composer_show_turbo_chip = content_width_px >= 460.0;
        let composer_compact_chips = content_width_px < 680.0;
        let composer_model_max_w = if content_width_px >= 680.0 {
            200.0
        } else if content_width_px >= 500.0 {
            140.0
        } else if content_width_px < 430. {
            56.0
        } else {
            90.0
        };
        let composer_show_overflow =
            !composer_show_thinking || !composer_show_memory_chip || !composer_show_turbo_chip;

        Self {
            header_show_theme,
            header_show_today,
            header_show_status_pills,
            header_model_max_w,
            composer_show_voice_label,
            composer_show_thinking,
            composer_show_memory_chip,
            composer_show_turbo_chip,
            composer_compact_chips,
            composer_model_max_w,
            composer_show_overflow,
        }
    }
}

/// True for intermediate assistant turns that only invoked tools (with optional thinking) and
/// produced no visible text or created files — hides the Copy/Speak/Regenerate/Branch bar.
fn is_intermediate_tool_turn(msg: &ChatMessage) -> bool {
    msg.role == ChatRole::Assistant
        && msg.text().trim().is_empty()
        && !msg.tool_calls().is_empty()
        && msg.created_files.is_empty()
}

fn format_telemetry_line(
    msg: &ChatMessage,
    extra_tel: Option<&crate::state::TelemetrySnapshot>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(ts) = format_hh_mm(msg.timestamp_epoch_ms) {
        parts.push(ts);
    }
    if let Some(s) = &msg.stat {
        let reported_tps = s
            .tokens_per_second
            .filter(|v| *v > 0.0)
            .or_else(|| extra_tel.map(|t| t.tok_per_sec).filter(|v| *v > 0.0));
        if let Some(tps) = reported_tps {
            parts.push(format!("{tps:.1} tok/s"));
        } else if s.duration_ms > 0 && s.output_tokens > 0 {
            let tps = (s.output_tokens as f64) / (s.duration_ms as f64 / 1000.0);
            parts.push(format!("{tps:.1} tok/s"));
        }
        if s.duration_ms > 0 {
            parts.push(format_duration_ms(s.duration_ms));
        }
        let total_tok = s.input_tokens + s.output_tokens;
        if total_tok > 0 {
            parts.push(format!("{total_tok} tok"));
        }
        let cache_hit = s
            .cache_hit_tokens
            .max(extra_tel.map(|t| t.cache_hit_tokens).unwrap_or(0));
        let turn_input = extra_tel
            .map(|t| t.input_tokens)
            .unwrap_or(0)
            .max(s.input_tokens);
        if cache_hit > 0 && turn_input > 0 {
            let pct = ((cache_hit as f64 / turn_input as f64) * 100.0)
                .round()
                .min(100.0) as i64;
            parts.push(format!("cache {pct}%"));
        }
        let cost = extra_tel.and_then(|t| t.estimated_cost_usd).or_else(|| {
            estimate_cost_usd(
                &s.service_id,
                &s.model_id,
                s.input_tokens,
                s.output_tokens,
                cache_hit,
            )
        });
        if let Some(usd) = cost
            && usd > 0.0
        {
            parts.push(format_cost_usd(usd));
        }
    } else if let Some(t) = extra_tel {
        if t.tok_per_sec > 0.0 {
            parts.push(format!("{:.1} tok/s", t.tok_per_sec));
        }
        if t.elapsed_ms > 0 {
            parts.push(format_duration_ms(t.elapsed_ms));
        }
        let total_tok = t.input_tokens + t.output_tokens;
        if total_tok > 0 {
            parts.push(format!("{total_tok} tok"));
        }
        if let Some(usd) = t.estimated_cost_usd
            && usd > 0.0
        {
            parts.push(format_cost_usd(usd));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn format_file_size(bytes: i64) -> String {
    let b = bytes.max(0) as u64;
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    }
}

fn render_created_file_card(
    id_prefix: &str,
    cf: &CreatedFile,
    palette: &GestuPalette,
    on_file_ctx: FileContextMenuCallback,
) -> impl IntoElement {
    let line = hairline(palette);
    let file_name = Path::new(&cf.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&cf.path)
        .to_string();
    let path_open = cf.path.clone();
    let path_reveal = cf.path.clone();
    let path_ctx = cf.path.clone();

    div()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(GestuRadius::CHIP))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            on_file_ctx(ev.position, PathBuf::from(&path_ctx), window, cx);
        })
        .child(icon(
            IconName::FileText,
            px(16.0),
            argb_to_hsla(palette.primary),
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(file_name),
                )
                .child(
                    div()
                        .font_family("JetBrains Mono")
                        .text_size(px(10.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(format_file_size(cf.size_bytes)),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-open")))
                .cursor_pointer()
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(GestuRadius::SNUG))
                .bg(argb_to_hsla(palette.primary_container))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(argb_to_hsla(palette.on_primary_container))
                .on_click(move |_, _, _| {
                    let _ = open_path_default(&path_open);
                })
                .child("Open"),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-reveal")))
                .cursor_pointer()
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(GestuRadius::SNUG))
                .bg(argb_to_hsla(palette.surface_container_high))
                .border_1()
                .border_color(line)
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .on_click(move |_, _, _| {
                    let _ = reveal_in_explorer(&path_reveal);
                })
                .child("Reveal"),
        )
}

pub(crate) fn open_path_default(path: &str) -> std::io::Result<()> {
    crate::ui::file_paths::open_path_default(Path::new(path))
}

pub(crate) fn reveal_in_explorer(path: &str) -> std::io::Result<()> {
    crate::ui::file_paths::reveal_in_explorer(Path::new(path))
}

fn msg_icon_action_btn(
    id: SharedString,
    glyph: IconName,
    label: &'static str,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(7.0))
        .py(px(4.0))
        .rounded(px(GestuRadius::SNUG))
        .hover(|s| {
            s.bg(argb_alpha(palette.on_background, 0.07))
                .text_color(argb_to_hsla(palette.on_background))
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .text_size(px(GestuTypeScale::SMALL))
        .text_color(argb_to_hsla(palette.on_surface_variant))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(icon(
            glyph,
            px(12.5),
            argb_alpha(palette.on_surface_variant, 0.78),
        ))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_storage::models::MessagePart;

    fn mk_assistant(parts: Vec<MessagePart>, created_files: Vec<CreatedFile>) -> ChatMessage {
        ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            parts,
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files,
        }
    }

    fn mk_tool_call() -> MessagePart {
        MessagePart::ToolCall {
            id: "tc1".into(),
            name: "web_search".into(),
            arguments: r#"{"query":"hikes"}"#.into(),
            thought_signature: None,
            responses_reasoning_items: None,
        }
    }

    #[test]
    fn intermediate_tool_turn_hides_action_bar_only_when_no_visible_answer() {
        let thinking_and_tool = mk_assistant(
            vec![
                MessagePart::Reasoning("checking web".into()),
                mk_tool_call(),
            ],
            vec![],
        );
        assert!(is_intermediate_tool_turn(&thinking_and_tool));

        let tool_only_whitespace = mk_assistant(
            vec![MessagePart::Text("   \n".into()), mk_tool_call()],
            vec![],
        );
        assert!(is_intermediate_tool_turn(&tool_only_whitespace));

        let answer_with_tool = mk_assistant(
            vec![
                MessagePart::Text("Here are 3 hikes:".into()),
                mk_tool_call(),
            ],
            vec![],
        );
        assert!(!is_intermediate_tool_turn(&answer_with_tool));

        let plain_answer = mk_assistant(vec![MessagePart::Text("Hello!".into())], vec![]);
        assert!(!is_intermediate_tool_turn(&plain_answer));

        let tool_with_file = mk_assistant(
            vec![mk_tool_call()],
            vec![CreatedFile {
                path: "out.md".into(),
                size_bytes: 42,
            }],
        );
        assert!(!is_intermediate_tool_turn(&tool_with_file));
    }

    #[test]
    fn agent_work_grouping_consolidates_interleaved_thoughts_and_tool_results() {
        let inter_thought = mk_assistant(
            vec![
                MessagePart::Reasoning("60 word thought".into()),
                mk_tool_call(),
            ],
            vec![],
        );
        assert!(is_agent_work_message(&inter_thought));

        let tool_res = ChatMessage {
            id: "t1".into(),
            role: ChatRole::Tool,
            parts: vec![MessagePart::ToolResult {
                tool_call_id: Some("tc1".into()),
                tool_name: Some("web_search".into()),
                content: "{\"ok\":true}".into(),
                duration_ms: Some(15),
            }],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        };
        assert!(is_agent_work_message(&tool_res));

        let commentary = mk_assistant(
            vec![MessagePart::Text("Checking now...".into()), mk_tool_call()],
            vec![],
        );
        assert!(!is_agent_work_message(&commentary));

        let final_reply = mk_assistant(
            vec![
                MessagePart::Reasoning("done".into()),
                MessagePart::Text("All finished.".into()),
            ],
            vec![],
        );
        assert!(!is_agent_work_message(&final_reply));
    }

    #[test]
    fn compact_windows_keep_navigation_and_controls_reachable() {
        assert!(compact_nav(340., 320.));
        assert!(compact_nav(900., 320.));
        assert!(!compact_nav(900., 700.));
        for width in [340., 360., 400., 460.] {
            let r = ChatResponsiveLayout::for_width(width);
            assert!(r.composer_show_overflow);
            assert!(r.composer_model_max_w + 250. <= width);
            assert!(!r.header_show_status_pills);
        }
    }

    #[test]
    fn responsive_layout_collapses_options_into_dot_menu_as_window_narrows() {
        let wide = ChatResponsiveLayout::for_width(900.0);
        assert!(wide.header_show_theme);
        assert!(wide.header_show_today);
        assert!(wide.header_show_status_pills);
        assert!(wide.composer_show_thinking);
        assert!(wide.composer_show_memory_chip);
        assert!(wide.composer_show_turbo_chip);
        assert!(!wide.composer_show_overflow);

        let medium = ChatResponsiveLayout::for_width(580.0);
        assert!(!medium.header_show_theme);
        assert!(medium.header_show_today);
        assert!(!medium.composer_show_thinking);
        assert!(medium.composer_show_memory_chip);
        assert!(medium.composer_show_turbo_chip);
        assert!(medium.composer_show_overflow);

        let narrow = ChatResponsiveLayout::for_width(370.0);
        assert!(!narrow.header_show_theme);
        assert!(!narrow.header_show_today);
        assert!(!narrow.header_show_status_pills);
        assert!(!narrow.composer_show_voice_label);
        assert!(!narrow.composer_show_thinking);
        assert!(!narrow.composer_show_memory_chip);
        assert!(!narrow.composer_show_turbo_chip);
        assert!(narrow.composer_show_overflow);
    }
}
