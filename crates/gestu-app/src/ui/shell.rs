use crate::turn_runtime::{lock_recover, read_recover, write_recover};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Local};
use gestu_storage::models::{ChatRole, SafetyPreset, TaskTrigger, WorkTaskStatus};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::{
    App, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, Focusable as _,
    FontWeight, ImageSource, InteractiveElement, IntoElement, KeyDownEvent, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, PlatformInput,
    Point, Render, ScrollDelta, ScrollEvent, ScrollSource, SharedString,
    StatefulInteractiveElement, Styled, StyledImage as _, TouchPhase, Window, WindowAppearance,
    div, img, point, prelude::FluentBuilder as _, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::icons::{IconName, icon};
use crate::state::{AppController, AppRoute, QuotaLockoutInfo, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline, sync_gpui_theme};
use crate::ui::approvals::render_approve_center;
use crate::ui::chat::{ChatCallbacks, StartEditFn, render_chat};
use crate::ui::harness::render_harness;
use crate::ui::help::{HELP_SEARCH_PLACEHOLDER, HelpCallbacks, HelpState, render_help_overlay};
use crate::ui::ledger::render_ledger;
use crate::ui::onboarding::{
    OnboardingCallbacks, OnboardingDraft, OnboardingStep, render_onboarding,
};
use crate::ui::palette::{
    FILE_CHIP, PALETTE_PLACEHOLDER, PaletteAction, PaletteCallbacks, PaletteEntry, PaletteState,
    REVIEW_CHIP, ROUTE_ENTRIES, join_relative, rank_entries, render_palette_overlay,
    step_selection, walk_project_files,
};
use crate::ui::projects::{
    AnnotationTarget, PROMPT_PLACEHOLDER, ProjectsCallbacks, ProjectsUiState,
    REVIEW_NOTE_PLACEHOLDER, ReviewUiAction, SCHEDULE_TIME_PLACEHOLDER,
    SCHEDULED_PROMPT_PLACEHOLDER, ScheduleKind, browser_width_for_drag, effective_selected_id,
    render_projects, scheduled_edit_prefill, scheduled_form_cron, title_from_prompt,
};
use crate::ui::settings::{SettingsInputs, render_settings};
use crate::ui::sidebar::{
    SidebarCallbacks, StartRenameFn, export_conversation_with_dialog, render_collapsed_sidebar,
    render_sidebar,
};
use crate::ui::studio::render_studio;
use crate::ui::survey::{
    SURVEY_EMAIL_PLACEHOLDER, SURVEY_REWARD_STEP, SURVEY_STEP_COUNT, SurveyCallbacks, SurveyInputs,
    SurveyUiState, render_survey_overlay, survey_note_placeholder,
};
use crate::ui::today::{render_today, render_today_drawer};
use crate::ui::tokens::{
    CalloutTone, EmbossedVariant, GestuRadius, GestuSemantics, GestuSpacing, bar_hairline,
    callout_shell, card_plate, embossed_button, modal_backdrop, recessed_well,
};

type EditingSlot = Arc<Mutex<Option<(usize, Entity<InputState>)>>>;
type RenamingSlot = Arc<Mutex<Option<(String, Entity<InputState>)>>>;
type LightboxSlot = Arc<Mutex<Option<(String, Arc<gpui_kit::Image>)>>>;

#[derive(Clone)]
enum ContextMenuKind {
    SidebarConversation {
        id: String,
        title: String,
        is_pinned: bool,
        folder_id: Option<String>,
    },
    ChatMessage {
        index: usize,
        role: ChatRole,
        text: String,
        is_error: bool,
        selected_text: Option<String>,
    },
    LocalFile {
        path: std::path::PathBuf,
        selected_text: Option<String>,
    },
}

#[derive(Clone)]
struct ActiveContextMenu {
    position: Point<Pixels>,
    kind: ContextMenuKind,
}

/// Windows-style middle-mouse-click auto-scroll state (works across every scrollable pane).
#[derive(Clone, Debug)]
struct AutoScrollState {
    anchor: Point<Pixels>,
    cursor: Point<Pixels>,
    last_tick: Instant,
    middle_held: bool,
    dragged_while_held: bool,
}

const AUTO_SCROLL_DEADZONE_PX: f32 = 12.0;

/// Computes the per-frame GPUI scroll pixel delta for a single axis given `cursor - anchor`
/// offset (in pixels) and frame elapsed `dt_secs`.
///
/// GPUI's `scroll_offset` decreases (becomes more negative) when scrolling down/right, so
/// moving the cursor below the anchor (`offset_px > 0`) emits a negative `delta` to scroll down.
pub(crate) fn auto_scroll_axis_delta(offset_px: f32, dt_secs: f32) -> f32 {
    let abs = offset_px.abs();
    if abs <= AUTO_SCROLL_DEADZONE_PX || dt_secs <= 0.0 {
        return 0.0;
    }
    let excess = abs - AUTO_SCROLL_DEADZONE_PX;
    let speed_px_per_sec = (excess * 4.5 + excess * excess * 0.045).min(3_600.0);
    let step = speed_px_per_sec * dt_secs.clamp(0.001, 0.05);
    if offset_px > 0.0 { -step } else { step }
}

fn schedule_auto_scroll_frame(
    slot: Arc<Mutex<Option<AutoScrollState>>>,
    running: Arc<AtomicBool>,
    follow_lock: std::rc::Rc<std::cell::Cell<bool>>,
    window: &mut Window,
) {
    if running.swap(true, Ordering::SeqCst) {
        return;
    }
    window.request_animation_frame();
    window.on_next_frame(move |window, app| {
        running.store(false, Ordering::SeqCst);
        let step = {
            let mut guard = lock_recover(&slot);
            if let Some(st) = guard.as_mut() {
                let now = Instant::now();
                let dt = now.saturating_duration_since(st.last_tick).as_secs_f32();
                st.last_tick = now;
                let off_x = f32::from(st.cursor.x) - f32::from(st.anchor.x);
                let off_y = f32::from(st.cursor.y) - f32::from(st.anchor.y);
                let dx = auto_scroll_axis_delta(off_x, dt);
                let dy = auto_scroll_axis_delta(off_y, dt);
                Some((st.anchor, dx, dy))
            } else {
                None
            }
        };
        if let Some((anchor, dx, dy)) = step {
            if dy > 0.0 {
                // Scrolling up releases chat follow-lock immediately so streaming doesn't fight it.
                follow_lock.set(false);
            }
            if dx.abs() > 0.05 || dy.abs() > 0.05 {
                let _ = window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: anchor,
                        delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
                        modifiers: Modifiers::default(),
                        touch_phase: TouchPhase::Moved,
                        source: ScrollSource::Pointer,
                    }),
                    app,
                );
            }
            // Keep ticking cleanly until the user cancels auto-scroll.
            if lock_recover(&slot).is_some() {
                schedule_auto_scroll_frame(slot, running, follow_lock, window);
            }
        }
    });
}

fn render_auto_scroll_anchor(state: &AutoScrollState, palette: &GestuPalette) -> impl IntoElement {
    let off_y = f32::from(state.cursor.y) - f32::from(state.anchor.y);
    let off_x = f32::from(state.cursor.x) - f32::from(state.anchor.x);
    let glyph = if off_y < -AUTO_SCROLL_DEADZONE_PX {
        "↑"
    } else if off_y > AUTO_SCROLL_DEADZONE_PX {
        "↓"
    } else if off_x < -AUTO_SCROLL_DEADZONE_PX {
        "←"
    } else if off_x > AUTO_SCROLL_DEADZONE_PX {
        "→"
    } else {
        "↕"
    };
    let size_px = 28.0;
    let left = (f32::from(state.anchor.x) - size_px * 0.5).max(0.0);
    let top = (f32::from(state.anchor.y) - size_px * 0.5).max(0.0);
    div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(size_px))
        .h(px(size_px))
        .rounded(px(size_px * 0.5))
        .bg(argb_alpha(palette.surface_container_high, 0.92))
        .border_1()
        .border_color(argb_alpha(palette.primary, 0.72))
        .shadow_md()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(14.0))
        .font_weight(FontWeight::BOLD)
        .text_color(argb_to_hsla(palette.primary))
        .child(glyph)
}

pub struct GestuShell {
    workspace: super::workspace::Workspace,
    ctrl: Arc<AppController>,
    sidebar_search: Entity<InputState>,
    help_search: Entity<InputState>,
    help_state: Arc<Mutex<HelpState>>,
    survey_inputs: SurveyInputs,
    survey_state: Arc<Mutex<SurveyUiState>>,
    palette_search: Entity<InputState>,
    palette_state: Arc<Mutex<PaletteState>>,
    new_folder_input: Entity<InputState>,
    folders_expanded: Arc<Mutex<bool>>,
    composer: Entity<TextareaState>,
    side_chat_input: Entity<TextareaState>,
    harness_prompt: Entity<TextareaState>,
    preview_editor: Entity<TextareaState>,
    plan_editor: crate::ui::approvals::PlanEditorInputs,
    harness_terminal: Entity<InputState>,
    subagent_followup: Entity<InputState>,
    projects_state: Arc<Mutex<ProjectsUiState>>,
    settings_inputs: SettingsInputs,
    onboarding_step: Arc<Mutex<OnboardingStep>>,
    onboarding_draft: Arc<Mutex<OnboardingDraft>>,
    show_onboarding: Arc<Mutex<bool>>,
    expanded_reasoning: Arc<Mutex<HashSet<String>>>,
    expanded_runs: Arc<Mutex<HashSet<String>>>,
    dynamic_ui_inputs: Arc<Mutex<HashMap<String, Entity<InputState>>>>,
    reply_review: crate::ui::follow_up::Review,
    editing_message: EditingSlot,
    renaming_conversation: RenamingSlot,
    lightbox_image: LightboxSlot,
    context_menu: Arc<Mutex<Option<ActiveContextMenu>>>,
    auto_scroll: Arc<Mutex<Option<AutoScrollState>>>,
    auto_scroll_running: Arc<AtomicBool>,
    status_banner: Option<String>,
    transcript_scroll: gpui_kit::ScrollHandle,
    scroll_memo: std::rc::Rc<std::cell::RefCell<(String, usize, bool, f32)>>,
    follow_lock: std::rc::Rc<std::cell::Cell<bool>>,
    transcript_window: std::rc::Rc<std::cell::Cell<usize>>,
    sidebar_auto_collapsed: bool,
    last_win_width_px: f32,
    _subscriptions: Vec<gpui_kit::Subscription>,
}

impl GestuShell {
    pub fn new(ctrl: Arc<AppController>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sidebar_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search chats..."));
        let help_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(HELP_SEARCH_PLACEHOLDER));
        let survey_inputs = SurveyInputs {
            notes: std::array::from_fn(|step| {
                cx.new(|cx| InputState::new(window, cx).placeholder(survey_note_placeholder(step)))
            }),
            email: cx.new(|cx| InputState::new(window, cx).placeholder(SURVEY_EMAIL_PLACEHOLDER)),
        };
        let palette_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(PALETTE_PLACEHOLDER));
        let palette_state = Arc::new(Mutex::new(PaletteState::new()));
        let new_folder_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New folder..."));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 5)
                .placeholder("Ask Gestu a question")
        });
        let side_chat_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .placeholder(crate::ui::side_chat::SIDE_CHAT_PLACEHOLDER)
        });
        let harness_prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 5)
                .placeholder("Ask the workspace agent…")
        });
        // S16-editor: Files-preview editor. Default multiline sizing (no
        // auto_grow, no placeholder) — value synced from the preview
        // content in `render_harness`.
        let preview_editor = cx.new(|cx| TextareaState::new(window, cx));
        let plan_editor = crate::ui::approvals::PlanEditorInputs::new(window, cx);
        let harness_terminal = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("PowerShell command (Enter to run in workspace)...")
        });
        let subagent_followup = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Send follow-up to this subagent...")
        });
        let projects_prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 5)
                .placeholder(PROMPT_PLACEHOLDER)
        });
        let browser_address = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::ui::projects::BROWSER_ADDRESS_PLACEHOLDER)
        });
        let browser_profile_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Profile name..."));
        let scheduled_prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 5)
                .placeholder(SCHEDULED_PROMPT_PLACEHOLDER)
        });
        let scheduled_time =
            cx.new(|cx| InputState::new(window, cx).placeholder(SCHEDULE_TIME_PLACEHOLDER));
        let projects_state = Arc::new(Mutex::new(ProjectsUiState::new(
            projects_prompt.clone(),
            browser_address.clone(),
            browser_profile_name.clone(),
            scheduled_prompt,
            scheduled_time,
        )));

        let settings_inputs = SettingsInputs::new(&ctrl, window, cx);

        // Desktop starts on Home with a provider choice. The optional
        // setup wizard remains available from Settings.
        let initial_show_onboarding = cfg!(feature = "project-lab")
            && !ctrl.settings.first_night_completed()
            && !ctrl.debug_server_enabled
            && ctrl.settings.configured_service_instances().is_empty();
        let initial_show_survey = if ctrl.debug_server_enabled {
            false
        } else {
            let now_ms = chrono::Utc::now().timestamp_millis();
            ctrl.settings.record_app_open(now_ms);
            !initial_show_onboarding
                && crate::market_survey::is_survey_eligible(&ctrl.settings, now_ms)
        };
        let survey_state = Arc::new(Mutex::new(SurveyUiState::new(initial_show_survey)));
        let initial_onboarding_draft = OnboardingDraft {
            total_privacy: ctrl.settings.total_privacy_mode(),
            read_replies_aloud: ctrl.settings.read_replies_aloud(),
            auto_update_check: ctrl.settings.update_check_enabled(),
            prefer_local: true,
            api_key_provider: None,
        };

        let comp_clone = composer.clone();
        let ctrl_enter = ctrl.clone();
        let enter_sub = cx.subscribe_in(
            &composer,
            window,
            move |_this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => {
                    let text = comp_clone.read(cx).value().to_string();
                    if !text.trim().is_empty() {
                        crate::ui::home::submit(&ctrl_enter, &comp_clone, text, window, cx);
                    }
                }
                InputEvent::Change => {
                    // Refresh so `/skill` autocomplete updates live while typing
                    cx.notify();
                }
                _ => {}
            },
        );

        let hp_clone = harness_prompt.clone();
        let harness_for_prompt = ctrl.harness.clone();
        let hp_sub = cx.subscribe_in(
            &harness_prompt,
            window,
            move |_this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => {
                    let text = hp_clone.read(cx).value().to_string();
                    if !text.trim().is_empty() {
                        hp_clone.update(cx, |st, c| st.set_value("", window, c));
                        harness_for_prompt.submit_agent_input(&text);
                        cx.notify();
                    }
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        );

        // S16-editor: re-render on editor typing so the preview Save
        // button's dirty state tracks the text (same Change -> notify
        // pattern as `harness_prompt` above).
        let pe_sub = cx.subscribe_in(
            &preview_editor,
            window,
            |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            },
        );

        let ht_clone = harness_terminal.clone();
        let harness_for_term = ctrl.harness.clone();
        let ht_sub = cx.subscribe_in(
            &harness_terminal,
            window,
            move |_this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    let cmd = ht_clone.read(cx).value().to_string();
                    if !cmd.trim().is_empty() {
                        ht_clone.update(cx, |st, c| st.set_value("", window, c));
                        harness_for_term.run_powershell_command(cmd);
                        cx.notify();
                    }
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        );

        let sf_clone = subagent_followup.clone();
        let sf_ctrl = ctrl.clone();
        let sf_sub = cx.subscribe_in(
            &subagent_followup,
            window,
            move |_this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    let text = sf_clone.read(cx).value().to_string();
                    let cid = read_recover(&sf_ctrl.current_conversation_id).clone();
                    if !text.trim().is_empty()
                        && let Some(aid) = super::agents::selected_agent_for(&cid)
                    {
                        sf_clone.update(cx, |st, c| st.set_value("", window, c));
                        sf_ctrl.send_subagent_followup(aid, text);
                        cx.notify();
                    }
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        );

        let search_sub = cx.subscribe_in(
            &sidebar_search,
            window,
            |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            },
        );

        let help_search_sub =
            cx.subscribe_in(&help_search, window, |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            });

        // S6b: palette typing re-ranks the list and resets the selection
        // to the first row.
        let palette_sub_state = palette_state.clone();
        let palette_search_sub = cx.subscribe_in(
            &palette_search,
            window,
            move |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    lock_recover(&palette_sub_state).selected = 0;
                    cx.notify();
                }
            },
        );

        let pj_state_change = projects_state.clone();
        let pj_sub = cx.subscribe_in(
            &projects_prompt,
            window,
            move |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    lock_recover(&pj_state_change).form_error = None;
                    cx.notify();
                }
            },
        );

        // S4: address bar Enter navigates the pane (normalized host-side;
        // the committed URL flows back via BrowserUrlChanged).
        let ba_ent = browser_address.clone();
        let ba_state = projects_state.clone();
        let ba_ctrl = ctrl.clone();
        let ba_sub = cx.subscribe_in(
            &browser_address,
            window,
            move |_this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    let text = ba_ent.read(cx).value().to_string();
                    if crate::browser_pane::navigate(&text) {
                        let url = crate::browser_pane::current_url();
                        let pid = {
                            let g = lock_recover(&ba_state);
                            effective_selected_id(
                                &ba_ctrl.projects_snapshot(),
                                g.selected_project_id.as_deref(),
                            )
                        };
                        if let Some(pid) = pid {
                            ba_ctrl.set_browser_url(&pid, &url);
                        }
                        ba_ent.update(cx, |st, c| st.set_value(url, window, c));
                    }
                    cx.notify();
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        );

        let bp_ent = browser_profile_name.clone();
        let bp_ctrl = ctrl.clone();
        let bp_sub = cx.subscribe_in(
            &browser_profile_name,
            window,
            move |_this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    let raw = bp_ent.read(cx).value().to_string();
                    match crate::browser_pane::create_profile(&raw, Some(raw.trim())) {
                        Ok(_) => {
                            let mut ui = lock_recover(&bp_ctrl.browser_profile_ui);
                            ui.show_new_profile = false;
                            ui.error = None;
                            bp_ent.update(cx, |st, c| st.set_value(String::new(), window, c));
                        }
                        Err(err) => {
                            let mut ui = lock_recover(&bp_ctrl.browser_profile_ui);
                            ui.error = Some(err);
                        }
                    }
                    cx.notify();
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            },
        );

        let s_search_sub = cx.subscribe_in(
            &settings_inputs.search,
            window,
            |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            },
        );

        let init_pal = sync_dwm_to_window(&ctrl, window);
        sync_gpui_theme(&init_pal, cx);

        // Calm ~8 FPS voice-orb animation ticker (only ticks when Voice Mode is actively
        // Listening or Speaking) + calm ~1 FPS live subagent timer refresh when workers run.
        {
            let ctrl_pulse = ctrl.clone();
            ctrl.runtime.spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_millis(125));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut sub_tick_count: u8 = 0;
                loop {
                    tick.tick().await;
                    let voice_active = ctrl_pulse.voice_mode()
                        && matches!(
                            ctrl_pulse.voice_phase(),
                            crate::voice::VoicePhase::Listening
                                | crate::voice::VoicePhase::Speaking
                        );
                    sub_tick_count = sub_tick_count.wrapping_add(1);
                    let live_timer_tick = sub_tick_count.is_multiple_of(8)
                        && (gestu_tools::subagent::SubagentManager::global().has_running()
                            || ctrl_pulse.active_runtime().has_active_tools());
                    if voice_active || live_timer_tick {
                        let _ = ctrl_pulse.ui_tx.send(UiNotification::Refresh);
                    }
                }
            });
        }

        // Background async UI notification bridge (coalesces consecutive Refresh bursts)
        if let Some(mut ui_rx) = lock_recover(&ctrl.ui_rx).take() {
            let win_handle = gpui_kit::Window::window_handle(window);
            cx.spawn(async move |weak_this, cx| {
                while let Some(first) = ui_rx.recv().await {
                    let mut batch = vec![first];
                    while let Ok(next) = ui_rx.try_recv() {
                        if matches!(next, UiNotification::Refresh)
                            && matches!(batch.last(), Some(UiNotification::Refresh))
                        {
                            continue;
                        }
                        batch.push(next);
                    }
                    let should_quit = batch.iter().any(|n| matches!(n, UiNotification::Quit));
                    let _ = weak_this.update(cx, |this, cx_view| {
                        for notif in &batch {
                            match notif {
                                UiNotification::Navigate(r) => {
                                    *write_recover(&this.ctrl.active_route) = *r;
                                }
                                UiNotification::NewChat => {
                                    this.ctrl.new_conversation();
                                }
                                UiNotification::ShowOnboarding => {
                                    *lock_recover(&this.onboarding_step) = OnboardingStep::Welcome;
                                    *lock_recover(&this.onboarding_draft) = OnboardingDraft {
                                        total_privacy: this.ctrl.settings.total_privacy_mode(),
                                        read_replies_aloud: this.ctrl.settings.read_replies_aloud(),
                                        auto_update_check: this
                                            .ctrl
                                            .settings
                                            .update_check_enabled(),
                                        prefer_local: true,
                                        api_key_provider: None,
                                    };
                                    *lock_recover(&this.show_onboarding) = true;
                                }
                                UiNotification::StatusMessage(msg) => {
                                    this.status_banner = Some(msg.clone());
                                }
                                UiNotification::OpenLocalModels
                                | UiNotification::OpenPlans
                                | UiNotification::AddApiProvider
                                | UiNotification::EditApiProvider(_) => {
                                    use crate::ui::settings::search::card_ids;
                                    let local = matches!(notif, UiNotification::OpenLocalModels);
                                    let inputs = &this.settings_inputs;
                                    let target = if local {
                                        card_ids::LOCAL_HUB
                                    } else if matches!(notif, UiNotification::OpenPlans) {
                                        card_ids::SERVICES_PRO
                                    } else {
                                        card_ids::SERVICES_PROVIDERS
                                    };
                                    inputs.open_card(target);
                                    *write_recover(&inputs.local_models_open) = true;
                                    *write_recover(&inputs.provider_add_open) =
                                        matches!(notif, UiNotification::AddApiProvider);
                                    *write_recover(&this.ctrl.active_settings_section) = if local {
                                        SettingsSection::LocalAi
                                    } else {
                                        SettingsSection::Services
                                    };
                                    *write_recover(&this.ctrl.active_route) = AppRoute::Settings;
                                    let _ = cx_view.update_window(win_handle, |_, win, app| {
                                        if let UiNotification::EditApiProvider(service) = notif {
                                            inputs.edit_api_provider(&this.ctrl, service, win, app);
                                            *write_recover(&inputs.provider_add_open) = false;
                                        }
                                        inputs.search.update(app, |s, c| s.set_value("", win, c));
                                    });
                                }
                                UiNotification::FreeSetupFinished(result) => {
                                    let _ = cx_view.update_window(win_handle, |_, win, app| {
                                        this.status_banner = crate::ui::home::finish_setup(
                                            &this.ctrl,
                                            &this.composer,
                                            result,
                                            win,
                                            app,
                                        );
                                    });
                                }
                                UiNotification::SurveyFinished(result) => {
                                    let mut st = lock_recover(&this.survey_state);
                                    st.submitting = false;
                                    match result {
                                        Ok(promo) => {
                                            st.error = None;
                                            st.promo_code = promo.clone();
                                            st.copied = false;
                                            st.step = SURVEY_REWARD_STEP;
                                        }
                                        Err(err) => {
                                            st.error = Some(err.clone());
                                        }
                                    }
                                }
                                UiNotification::DictationText(spoken) => {
                                    let comp = this.composer.clone();
                                    let spoken_owned = spoken.clone();
                                    let _ = cx_view.update_window(win_handle, |_, win, app| {
                                        let cur = comp.read(app).value().to_string();
                                        let next = if cur.trim().is_empty() {
                                            spoken_owned
                                        } else {
                                            format!("{cur} {spoken_owned}")
                                        };
                                        comp.update(app, |st, c| st.set_value(next, win, c));
                                    });
                                }
                                UiNotification::PrefillDraft(draft) => {
                                    *write_recover(&this.ctrl.active_route) = AppRoute::Chat;
                                    let comp = this.composer.clone();
                                    let draft_owned = draft.clone();
                                    let _ = cx_view.update_window(win_handle, |_, win, app| {
                                        comp.update(app, |st, c| st.set_value(draft_owned, win, c));
                                    });
                                }
                                UiNotification::ThemeChanged => {
                                    let _ = cx_view.update_window(win_handle, |_, win, app| {
                                        let pal = sync_dwm_to_window(&this.ctrl, win);
                                        sync_gpui_theme(&pal, app);
                                    });
                                }
                                UiNotification::WindowActivate => {
                                    let _ = cx_view.update_window(win_handle, |_, win, _| {
                                        win.activate_window();
                                    });
                                }
                                UiNotification::Quit => {
                                    this.ctrl.shutdown();
                                    cx_view.quit();
                                }
                                UiNotification::Refresh => {}
                                UiNotification::OpenUrl(url) => {
                                    if url.starts_with("https://") {
                                        cx_view.open_url(url);
                                    }
                                }
                                UiNotification::BrowserPick(payload) => {
                                    // S4 Design Mode: page disarmed itself;
                                    // mirror host-side, close the Browser
                                    // view to reveal the prompt it fills,
                                    // and append/replace with pick context
                                    // (empty prompt -> replace, else append).
                                    this.ctrl.browser_design_mode.store(false, Ordering::SeqCst);
                                    crate::browser_pane::set_design_mode(false);
                                    // Explicit hide (S4 fix): the view
                                    // closes below, but do not rely on an
                                    // empty frame to hide the native pane.
                                    tracing::info!(
                                        payload_len = payload.len(),
                                        "BrowserPick received, hiding pane"
                                    );
                                    // S4b: a pick closes the Browser
                                    // view — dock first if popped (then
                                    // hide), and reset the UI flag.
                                    let was_popped = {
                                        let mut g = lock_recover(&this.projects_state);
                                        let was = g.browser_popped;
                                        g.browser_popped = false;
                                        was
                                    };
                                    if was_popped {
                                        crate::browser_pane::dock();
                                    }
                                    crate::browser_pane::hide();
                                    if let Some(pick) = crate::browser_pane::parse_pick(payload) {
                                        let prompt_ent = {
                                            let mut g = lock_recover(&this.projects_state);
                                            g.browser_open = false;
                                            g.browser_popped = false;
                                            g.show_new_job_form = true;
                                            g.prompt.clone()
                                        };
                                        *write_recover(&this.ctrl.active_route) =
                                            AppRoute::Projects;
                                        let _ = cx_view.update_window(win_handle, |_, win, app| {
                                            let cur = prompt_ent.read(app).value().to_string();
                                            let next = crate::browser_pane::format_pick_prompt(
                                                &cur, &pick,
                                            );
                                            prompt_ent
                                                .update(app, |st, c| st.set_value(next, win, c));
                                        });
                                    }
                                }
                                UiNotification::BrowserUrlChanged(url) => {
                                    // S4: sync per-project URL + address bar.
                                    // Guard against a stale page-load from a
                                    // previous project's navigation landing
                                    // after the user switched projects.
                                    if url == &crate::browser_pane::current_url() {
                                        let (pid, addr_ent) = {
                                            let g = lock_recover(&this.projects_state);
                                            (
                                                effective_selected_id(
                                                    &this.ctrl.projects_snapshot(),
                                                    g.selected_project_id.as_deref(),
                                                ),
                                                g.browser_address.clone(),
                                            )
                                        };
                                        if let Some(pid) = pid {
                                            this.ctrl.set_browser_url(&pid, url);
                                        }
                                        let url_owned = url.clone();
                                        let _ = cx_view.update_window(win_handle, |_, win, app| {
                                            let focused = addr_ent
                                                .read(app)
                                                .focus_handle(app)
                                                .is_focused(win);
                                            if !focused {
                                                addr_ent.update(app, |st, c| {
                                                    st.set_value(url_owned, win, c)
                                                });
                                            }
                                        });
                                    }
                                }
                                UiNotification::BrowserClosed => {
                                    let mut g = lock_recover(&this.projects_state);
                                    g.browser_popped = false;
                                }
                                UiNotification::BrowserTabsChanged => {
                                    let url_now = crate::browser_pane::current_url();
                                    let addr_ent = {
                                        let g = lock_recover(&this.projects_state);
                                        g.browser_address.clone()
                                    };
                                    let _ = cx_view.update_window(win_handle, |_, win, app| {
                                        let focused =
                                            addr_ent.read(app).focus_handle(app).is_focused(win);
                                        if !focused {
                                            addr_ent
                                                .update(app, |st, c| st.set_value(url_now, win, c));
                                        }
                                    });
                                }
                                UiNotification::DebugOpenDialog => {
                                    crate::dialogs::run(
                                        cx_view,
                                        || {
                                            rfd::FileDialog::new()
                                                .set_title("Gestu dialog check")
                                                .pick_folder()
                                        },
                                        |_, _| {},
                                    );
                                }
                            }
                        }
                        cx_view.notify();
                    });
                    if should_quit {
                        break;
                    }
                }
            })
            .detach();
        }

        Self {
            ctrl,
            sidebar_search,
            help_search,
            help_state: Arc::new(Mutex::new(HelpState::new())),
            survey_inputs,
            survey_state,
            palette_search,
            palette_state,
            new_folder_input,
            folders_expanded: Arc::new(Mutex::new(false)),
            composer,
            side_chat_input,
            harness_prompt,
            preview_editor,
            plan_editor,
            harness_terminal,
            subagent_followup,
            projects_state,
            workspace: Default::default(),
            settings_inputs,
            onboarding_step: Arc::new(Mutex::new(OnboardingStep::Welcome)),
            onboarding_draft: Arc::new(Mutex::new(initial_onboarding_draft)),
            show_onboarding: Arc::new(Mutex::new(initial_show_onboarding)),
            expanded_reasoning: Arc::new(Mutex::new(HashSet::new())),
            expanded_runs: Arc::new(Mutex::new(HashSet::new())),
            dynamic_ui_inputs: Arc::new(Mutex::new(HashMap::new())),
            reply_review: Default::default(),
            editing_message: Arc::new(Mutex::new(None)),
            renaming_conversation: Arc::new(Mutex::new(None)),
            lightbox_image: Arc::new(Mutex::new(None)),
            context_menu: Arc::new(Mutex::new(None)),
            auto_scroll: Arc::new(Mutex::new(None)),
            auto_scroll_running: Arc::new(AtomicBool::new(false)),
            status_banner: None,
            sidebar_auto_collapsed: false,
            last_win_width_px: 0.0,
            transcript_scroll: gpui_kit::ScrollHandle::new(),
            scroll_memo: Default::default(),
            follow_lock: std::rc::Rc::new(std::cell::Cell::new(true)),
            transcript_window: std::rc::Rc::new(std::cell::Cell::new(
                crate::ui::chat::DEFAULT_TRANSCRIPT_WINDOW,
            )),
            _subscriptions: vec![
                enter_sub,
                hp_sub,
                pe_sub,
                ht_sub,
                sf_sub,
                search_sub,
                help_search_sub,
                palette_search_sub,
                s_search_sub,
                pj_sub,
                ba_sub,
                bp_sub,
            ],
        }
    }
}

impl Drop for GestuShell {
    fn drop(&mut self) {
        self.ctrl.flush_pending_geometry();
    }
}

/// S6b: palette entries, captured when Ctrl+K opens the palette (the
/// shell stores them in `PaletteState`). Order: routes (with chord
/// chips), quick actions, projects, awaiting-review tasks (boosted),
/// conversations (first 200), then files per project (walker-capped).
fn build_palette_entries(ctrl: &AppController) -> Vec<PaletteEntry> {
    /// Per-project file cap for the palette walk (UI-thread bound).
    const FILES_PER_PROJECT_CAP: usize = 200;
    /// Conversation rows offered in the palette.
    const MAX_CONVERSATIONS: usize = 200;

    let mut out: Vec<PaletteEntry> = Vec::new();
    let projects_unlocked = !ctrl.is_feature_locked(gestu_llm::pro::ProFeature::GestuBuild);
    for &(route, label, chip) in &ROUTE_ENTRIES {
        let label = if route == AppRoute::Projects && !projects_unlocked {
            "Projects · Pro"
        } else {
            label
        };
        out.push(PaletteEntry::new(label, PaletteAction::GotoRoute(route)).with_chip(chip));
    }
    out.push(PaletteEntry::new(
        if projects_unlocked {
            "New project"
        } else {
            "New project · Pro"
        },
        PaletteAction::NewProject,
    ));
    out.push(PaletteEntry::new("New job\u{2026}", PaletteAction::NewJob));
    out.push(PaletteEntry::new("Help", PaletteAction::OpenHelp));

    let projects = ctrl.projects_snapshot();
    let mut awaiting_review: Vec<PaletteEntry> = Vec::new();
    for project in &projects {
        for task in ctrl.project_tasks_snapshot(&project.id) {
            if task.status == WorkTaskStatus::AwaitingReview {
                awaiting_review.push(PaletteEntry {
                    label: task.title.clone(),
                    chip: Some(REVIEW_CHIP.to_string()),
                    boost: true,
                    action: PaletteAction::OpenReviewTask {
                        project_id: project.id.clone(),
                        task_id: task.id.clone(),
                    },
                });
            }
        }
    }
    // "Review jobs" boosts to the top of the empty-query list only while
    // something is actually awaiting review.
    out.push(
        PaletteEntry::new("Review jobs", PaletteAction::GotoRoute(AppRoute::Projects))
            .with_boost(!awaiting_review.is_empty()),
    );

    for project in &projects {
        out.push(PaletteEntry::new(
            project.name.clone(),
            PaletteAction::OpenProject(project.id.clone()),
        ));
    }
    out.extend(awaiting_review);

    let conversations = Arc::clone(&*read_recover(&ctrl.saved_conversations));
    for conv in conversations.iter().take(MAX_CONVERSATIONS) {
        let label = if conv.title.trim().is_empty() {
            "Untitled chat".to_string()
        } else {
            conv.title.clone()
        };
        out.push(PaletteEntry::new(
            label,
            PaletteAction::OpenConversation(conv.id.clone()),
        ));
    }

    for project in &projects {
        let rel_paths = walk_project_files(
            std::path::Path::new(&project.root_path),
            FILES_PER_PROJECT_CAP,
        );
        for rel in rel_paths {
            out.push(PaletteEntry {
                label: rel.clone(),
                chip: Some(FILE_CHIP.to_string()),
                boost: false,
                action: PaletteAction::OpenFile {
                    project_id: project.id.clone(),
                    path: rel,
                },
            });
        }
    }
    out
}

fn sync_dwm_to_window(ctrl: &AppController, window: &Window) -> GestuPalette {
    let sys_dark = matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let pal = ctrl.current_palette(sys_dark);
    let (is_dark, cap, txt, brd) = pal.dwm_rgb();
    if let Ok(wh) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(h) = wh.as_raw()
    {
        gestu_win::chrome::apply_dwm_chrome(h.hwnd.get(), is_dark, cap, txt, brd);
    }
    pal
}

impl Render for GestuShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sys_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let palette = self.ctrl.current_palette(sys_dark);
        let ui_scale = self.ctrl.settings.ui_scale().clamp(0.85, 1.35);
        let active_route = *read_recover(&self.ctrl.active_route);
        if !super::workspace::chat(active_route)
            && self.ctrl.voice_mode()
            && !self.ctrl.capture.hands_free.load(Ordering::SeqCst)
        {
            self.ctrl.end_voice_session();
        }

        // Schedule debounced geometry persistence off the UI thread (>=400ms settle or on shutdown)
        let bounds = window.bounds();
        let cur_geom = gestu_win::host::WindowGeometry {
            x: f32::from(bounds.origin.x).round(),
            y: f32::from(bounds.origin.y).round(),
            width: f32::from(bounds.size.width).round(),
            height: f32::from(bounds.size.height).round(),
        };
        self.ctrl.schedule_geometry_save(cur_geom);

        let composer = self.composer.clone();
        let expanded = lock_recover(&self.expanded_reasoning).clone();
        let expanded_ref = self.expanded_reasoning.clone();
        let expanded_runs = lock_recover(&self.expanded_runs).clone();
        let expanded_runs_ref = self.expanded_runs.clone();
        let sidebar_search = self.sidebar_search.clone();
        let new_folder_input = self.new_folder_input.clone();
        let folders_expanded = *lock_recover(&self.folders_expanded);
        let folders_toggle_ref = self.folders_expanded.clone();
        let ctrl = self.ctrl.clone();
        let status_banner = self.status_banner.clone();
        let editing_snapshot = lock_recover(&self.editing_message).clone();
        let renaming_snapshot = lock_recover(&self.renaming_conversation).clone();
        let lightbox_snapshot = lock_recover(&self.lightbox_image).clone();
        let help_open_snapshot = lock_recover(&self.help_state).open;
        let help_query = if help_open_snapshot {
            self.help_search.read(cx).value().to_string()
        } else {
            String::new()
        };
        let palette_open_snapshot = lock_recover(&self.palette_state).open;
        let (palette_ranked, palette_selected) = if palette_open_snapshot {
            let query = self.palette_search.read(cx).value().to_string();
            let ranked = rank_entries(&query, lock_recover(&self.palette_state).entries.clone());
            let selected = if ranked.is_empty() {
                0
            } else {
                let mut st = lock_recover(&self.palette_state);
                let clamped = st.selected.min(ranked.len() - 1);
                if st.selected != clamped {
                    st.selected = clamped;
                }
                clamped
            };
            (ranked, selected)
        } else {
            (Vec::new(), 0)
        };
        let ctx_menu_snapshot = lock_recover(&self.context_menu).clone();
        let quota_lockout = read_recover(&self.ctrl.quota_lockout).clone();

        // Sidebar callbacks
        let ren_slot_start = self.renaming_conversation.clone();
        let ren_slot_commit = self.renaming_conversation.clone();
        let ren_slot_cancel = self.renaming_conversation.clone();
        let ctrl_ren_commit = ctrl.clone();
        let ctx_slot_sidebar = self.context_menu.clone();

        let sidebar_callbacks = SidebarCallbacks {
            on_start_rename: Arc::new(move |cid, cur_title, window, app| {
                let ent = app.new(|cx_in| {
                    InputState::new(window, cx_in)
                        .default_value(cur_title)
                        .placeholder("Conversation title...")
                });
                let fh = ent.read(app).focus_handle(app);
                fh.focus(window, app);
                *lock_recover(&ren_slot_start) = Some((cid, ent));
                app.refresh_windows();
            }),
            on_commit_rename: Arc::new(move |app| {
                let item = lock_recover(&ren_slot_commit).take();
                if let Some((cid, ent)) = item {
                    let title = ent.read(app).value().to_string();
                    ctrl_ren_commit.rename_conversation(&cid, &title);
                }
                app.refresh_windows();
            }),
            on_cancel_rename: Arc::new(move |app| {
                *lock_recover(&ren_slot_cancel) = None;
                app.refresh_windows();
            }),
            on_toggle_folders: Arc::new(move |app| {
                let mut g = lock_recover(&folders_toggle_ref);
                *g = !*g;
                app.refresh_windows();
            }),
            on_open_context_menu: Arc::new(move |pos, id, title, is_pinned, folder_id, app| {
                *lock_recover(&ctx_slot_sidebar) = Some(ActiveContextMenu {
                    position: pos,
                    kind: ContextMenuKind::SidebarConversation {
                        id,
                        title,
                        is_pinned,
                        folder_id,
                    },
                });
                app.refresh_windows();
            }),
            on_open_help: {
                let help_slot = self.help_state.clone();
                let help_search_ent = self.help_search.clone();
                Arc::new(move |window, app| {
                    lock_recover(&help_slot).open = true;
                    let fh = help_search_ent.read(app).focus_handle(app);
                    fh.focus(window, app);
                    app.refresh_windows();
                })
            },
            on_toggle_side_chat: {
                let side_ctrl = ctrl.clone();
                let side_ent = self.side_chat_input.clone();
                Arc::new(move |window, app| {
                    let next = !side_ctrl.side_chat_is_open();
                    side_ctrl.side_chat_set_open(next);
                    if next {
                        let fh = side_ent.read(app).focus_handle(app);
                        fh.focus(window, app);
                    }
                    app.refresh_windows();
                })
            },
        };

        // Chat callbacks
        let edit_slot_start = self.editing_message.clone();
        let edit_slot_commit = self.editing_message.clone();
        let edit_slot_cancel = self.editing_message.clone();
        let ctrl_edit_commit = ctrl.clone();
        let lb_slot_open = self.lightbox_image.clone();
        let ctx_slot_chat = self.context_menu.clone();

        let chat_callbacks = ChatCallbacks {
            on_toggle_reasoning: Arc::new(move |msg_id| {
                let mut guard = lock_recover(&expanded_ref);
                if !guard.remove(&msg_id) {
                    guard.insert(msg_id);
                }
            }),
            on_start_edit: Arc::new(move |idx, cur_text, window, app| {
                let ent = app.new(|cx_in| {
                    InputState::new(window, cx_in)
                        .default_value(cur_text)
                        .placeholder("Edit message...")
                });
                let fh = ent.read(app).focus_handle(app);
                fh.focus(window, app);
                *lock_recover(&edit_slot_start) = Some((idx, ent));
                app.refresh_windows();
            }),
            on_commit_edit: Arc::new(move |app| {
                let item = lock_recover(&edit_slot_commit).take();
                if let Some((idx, ent)) = item {
                    let text = ent.read(app).value().to_string();
                    ctrl_edit_commit.edit_and_resend_message(idx, text);
                }
                app.refresh_windows();
            }),
            on_cancel_edit: Arc::new(move |app| {
                *lock_recover(&edit_slot_cancel) = None;
                app.refresh_windows();
            }),
            on_open_image_preview: Arc::new(move |label, img_h, app| {
                *lock_recover(&lb_slot_open) = Some((label, img_h));
                app.refresh_windows();
            }),
            on_open_context_menu: Arc::new(
                move |pos, index, _id, role, text, is_error, window, app| {
                    let sel = gpui_kit::base::TextSelection::selected_text(window, app);
                    let selected_text = (!sel.trim().is_empty()).then_some(sel);
                    *lock_recover(&ctx_slot_chat) = Some(ActiveContextMenu {
                        position: pos,
                        kind: ContextMenuKind::ChatMessage {
                            index,
                            role,
                            text,
                            is_error,
                            selected_text,
                        },
                    });
                    app.refresh_windows();
                },
            ),
            on_open_file_context_menu: {
                let ctx_slot_file = self.context_menu.clone();
                Arc::new(move |pos, path, window, app| {
                    let sel = gpui_kit::base::TextSelection::selected_text(window, app);
                    let selected_text = (!sel.trim().is_empty()).then_some(sel);
                    *lock_recover(&ctx_slot_file) = Some(ActiveContextMenu {
                        position: pos,
                        kind: ContextMenuKind::LocalFile {
                            path,
                            selected_text,
                        },
                    });
                    app.refresh_windows();
                })
            },
            transcript_scroll: self.transcript_scroll.clone(),
            scroll_memo: self.scroll_memo.clone(),
            follow_lock: self.follow_lock.clone(),
            transcript_window: self.transcript_window.clone(),
            plan_editor: self.plan_editor.clone(),
        };

        // Tree / explorer / review file context menu: clears `selected_text` so
        // stale chat text selections never leak into Files tree right-click menus.
        let on_tree_file_context_menu: crate::ui::selectable_text::FileContextMenuCallback = {
            let ctx_slot_tree = self.context_menu.clone();
            Arc::new(move |pos, path, _window, app| {
                *lock_recover(&ctx_slot_tree) = Some(ActiveContextMenu {
                    position: pos,
                    kind: ContextMenuKind::LocalFile {
                        path,
                        selected_text: None,
                    },
                });
                app.refresh_windows();
            })
        };

        // Projects callbacks: state-mutating actions against the shell-owned
        // ProjectsUiState slot (sidebar rename-slot precedent).
        let pj_slot_select = self.projects_state.clone();
        let ctrl_pj_select = ctrl.clone();
        let pj_slot_new = self.projects_state.clone();
        let ctrl_pj_new = ctrl.clone();
        let pj_slot_preset = self.projects_state.clone();
        let pj_slot_start = self.projects_state.clone();
        let ctrl_pj_start = ctrl.clone();
        let pj_slot_toggle = self.projects_state.clone();
        let pj_slot_finished = self.projects_state.clone();
        let pj_slot_clear = self.projects_state.clone();
        let ctrl_pj_clear = ctrl.clone();
        let pj_slot_pop = self.projects_state.clone();
        let ctrl_pj_toggle = ctrl.clone();
        let pj_slot_sched_create = self.projects_state.clone();
        let ctrl_pj_sched_create = ctrl.clone();
        let pj_slot_sched_kind = self.projects_state.clone();
        let pj_slot_sched_weekday = self.projects_state.clone();
        let pj_slot_sched_preset = self.projects_state.clone();
        let ctrl_pj_sched_delete = ctrl.clone();
        let pj_slot_sched_delete = self.projects_state.clone();
        let pj_slot_sched_edit = self.projects_state.clone();
        let ctrl_pj_sched_edit = ctrl.clone();
        let pj_slot_sched_cancel = self.projects_state.clone();

        let pj_slot_filter = pj_slot_finished.clone();
        let projects_callbacks = ProjectsCallbacks {
            on_open_file_context_menu: on_tree_file_context_menu.clone(),
            on_select_project: Arc::new(move |pid, app| {
                let (browser_open, was_popped) = {
                    let mut g = lock_recover(&pj_slot_select);
                    g.selected_project_id = Some(pid.clone());
                    g.error = None;
                    g.form_error = None;
                    g.show_new_job_form = false;
                    // Landing on a project always shows its job list —
                    // re-clicking the current project exits any open review.
                    g.review_task_id = None;
                    g.review_error = None;
                    g.annotation_target = None;
                    // S4b: project switch docks a popped pane first
                    // (the navigate below then swaps the page docked).
                    let was_popped = g.browser_popped;
                    g.browser_popped = false;
                    (g.browser_open, was_popped)
                };
                if was_popped {
                    crate::browser_pane::dock();
                }
                if browser_open {
                    // S4 singleton pane: swap to the newly selected
                    // project's page (stored URL or the start page);
                    // BrowserUrlChanged syncs the address bar back.
                    ctrl_pj_select
                        .browser_design_mode
                        .store(false, Ordering::SeqCst);
                    crate::browser_pane::set_design_mode(false);
                    let url = ctrl_pj_select
                        .browser_url_for(&pid)
                        .unwrap_or_else(|| crate::browser_pane::DEFAULT_START_URL.to_string());
                    crate::browser_pane::navigate(&url);
                }
                app.refresh_windows();
            }),
            on_toggle_browser: Arc::new(move |window, app| {
                let opening = {
                    let mut g = lock_recover(&pj_slot_toggle);
                    g.browser_open = !g.browser_open;
                    if g.browser_open {
                        // S4b: reopening always starts docked (the
                        // close path below already docked + reset).
                        g.browser_popped = false;
                    }
                    g.browser_open
                };
                tracing::info!(browser_open = opening, "projects on_toggle_browser");
                if opening {
                    let pid = {
                        let g = lock_recover(&pj_slot_toggle);
                        effective_selected_id(
                            &ctrl_pj_toggle.projects_snapshot(),
                            g.selected_project_id.as_deref(),
                        )
                    };
                    let (url, addr_ent) = {
                        let g = lock_recover(&pj_slot_toggle);
                        (
                            pid.as_deref()
                                .and_then(|p| ctrl_pj_toggle.browser_url_for(p)),
                            g.browser_address.clone(),
                        )
                    };
                    let url =
                        url.unwrap_or_else(|| crate::browser_pane::DEFAULT_START_URL.to_string());
                    if let Some(pid) = pid.as_deref() {
                        ctrl_pj_toggle.set_browser_url(pid, &url);
                    }
                    addr_ent.update(app, |st, c| st.set_value(url.clone(), window, c));
                    crate::browser_pane::navigate(&url);
                } else {
                    // Explicit hide (S4 fix) — do not rely on the next
                    // frame simply not reporting a placement. Also
                    // disarm Design Mode so it cannot stay armed
                    // invisibly. S4b: closing while popped docks
                    // first, then hides.
                    let was_popped = {
                        let mut g = lock_recover(&pj_slot_toggle);
                        let was = g.browser_popped;
                        g.browser_popped = false;
                        was
                    };
                    if was_popped {
                        crate::browser_pane::dock();
                    }
                    ctrl_pj_toggle
                        .browser_design_mode
                        .store(false, Ordering::SeqCst);
                    crate::browser_pane::set_design_mode(false);
                    crate::browser_pane::hide();
                }
                app.refresh_windows();
            }),
            // S4b: pop-out/dock toggle — flip the UI flag, then tell
            // the host (pop_out/dock are send-and-log; the host owns
            // the pending/idempotent state machine).
            on_pop_out_toggle: Arc::new(move |_window, app| {
                let popped = {
                    let mut g = lock_recover(&pj_slot_pop);
                    g.browser_popped = !g.browser_popped;
                    g.browser_popped
                };
                tracing::info!(browser_popped = popped, "projects on_pop_out_toggle");
                if popped {
                    crate::browser_pane::pop_out();
                } else {
                    crate::browser_pane::dock();
                }
                app.refresh_windows();
            }),
            // Browser right-pane divider drag (same clamp convention
            // as the harness splitter; browser is the right pane, so
            // dragging right shrinks it).
            on_browser_drag_start: {
                let slot = self.projects_state.clone();
                Arc::new(move |mouse_x: f32, app: &mut App| {
                    let mut g = lock_recover(&slot);
                    g.browser_drag_start = Some((mouse_x, g.browser_pane_width));
                    drop(g);
                    tracing::info!(mouse_x, "browser divider drag start");
                    // Hide the native pane for the drag so pointer moves
                    // keep reaching GPUI even over the browser rect.
                    crate::browser_pane::drag_hide(true);
                    app.refresh_windows();
                })
            },
            on_browser_drag_move: {
                let slot = self.projects_state.clone();
                Arc::new(move |mouse_x: f32, app: &mut App| {
                    let changed = {
                        let mut g = lock_recover(&slot);
                        match g.browser_drag_start {
                            Some((start_x, start_width)) => {
                                let next = browser_width_for_drag(start_width, start_x, mouse_x);
                                if next != g.browser_pane_width {
                                    g.browser_pane_width = next;
                                    true
                                } else {
                                    false
                                }
                            }
                            None => false,
                        }
                    };
                    if changed {
                        app.refresh_windows();
                    }
                })
            },
            on_browser_drag_end: {
                let slot = self.projects_state.clone();
                Arc::new(move |app: &mut App| {
                    let was = lock_recover(&slot).browser_drag_start.take().is_some();
                    tracing::info!(was, "browser divider drag end");
                    if was {
                        crate::browser_pane::drag_hide(false);
                        app.refresh_windows();
                    }
                })
            },
            // Segmented jobs-list filter (Needs review/Working/Failed/Finished/All).
            on_set_filter: Arc::new(move |filter, app| {
                {
                    let mut g = lock_recover(&pj_slot_filter);
                    g.filter = filter;
                }
                app.refresh_windows();
            }),
            // Progressive disclosure: expand/collapse the new-job form.
            on_toggle_new_job: Arc::new(move |app| {
                {
                    let mut g = lock_recover(&pj_slot_finished);
                    g.show_new_job_form = !g.show_new_job_form;
                }
                app.refresh_windows();
            }),
            // Clear finished jobs in the selected project (gate-confirmed).
            on_clear_finished: Arc::new(move |pid, app| {
                let ctrl_c = ctrl_pj_clear.clone();
                let slot_c = pj_slot_clear.clone();
                {
                    let mut g = lock_recover(&slot_c);
                    // One clear at a time: a second click while the consent
                    // gate is outstanding must not spawn a duplicate gate.
                    if g.clear_finished_pending {
                        return;
                    }
                    g.clear_finished_pending = true;
                    g.error = None;
                }
                ctrl_c.clone().runtime.spawn(async move {
                    let res = ctrl_c.clear_finished_jobs(&pid).await;
                    let mut g = lock_recover(&slot_c);
                    g.clear_finished_pending = false;
                    match res {
                        Ok(_) => g.error = None,
                        Err(e) => g.error = Some(e),
                    }
                });
                app.refresh_windows();
            }),
            // S7b: validate the scheduled form (pure helper in
            // projects.rs) and create the project-bound task; the
            // prompt is cleared only on success, like `on_start_job`.
            on_create_scheduled: Arc::new(move |window, app| {
                let (pid, prompt_ent, time_ent, kind, weekday, preset, editing_id) = {
                    let g = lock_recover(&pj_slot_sched_create);
                    (
                        effective_selected_id(
                            &ctrl_pj_sched_create.projects_snapshot(),
                            g.selected_project_id.as_deref(),
                        ),
                        g.scheduled_prompt.clone(),
                        g.scheduled_time.clone(),
                        g.scheduled_kind,
                        g.scheduled_weekday,
                        g.scheduled_preset,
                        g.editing_scheduled_id.clone(),
                    )
                };
                let Some(pid) = pid else { return };
                let prompt_text = prompt_ent.read(app).value().to_string();
                let time_text = time_ent.read(app).value().to_string();
                let weekday_opt = match kind {
                    ScheduleKind::Weekly => Some(weekday),
                    _ => None,
                };
                let validated = scheduled_form_cron(&prompt_text, &time_text, kind, weekday_opt);
                match validated {
                    Err(e) => {
                        let mut g = lock_recover(&pj_slot_sched_create);
                        g.scheduled_error = Some(e);
                    }
                    Ok((prompt, cron)) => {
                        // S31: in edit mode the same submit saves the
                        // loaded task in place and clears edit state +
                        // form; otherwise it creates as before.
                        if let Some(edit_id) = editing_id {
                            match ctrl_pj_sched_create.update_scheduled_task(
                                &edit_id,
                                &pid,
                                &title_from_prompt(&prompt),
                                &prompt,
                                &cron,
                                Some(preset.id()),
                            ) {
                                Ok(_) => {
                                    {
                                        let mut g = lock_recover(&pj_slot_sched_create);
                                        g.scheduled_error = None;
                                        g.editing_scheduled_id = None;
                                        g.scheduled_kind = ScheduleKind::EveryDay;
                                        g.scheduled_weekday = 1;
                                        g.scheduled_preset = SafetyPreset::Safe;
                                    }
                                    prompt_ent.update(app, |st, c| st.set_value("", window, c));
                                    time_ent.update(app, |st, c| st.set_value("", window, c));
                                }
                                Err(e) => {
                                    let mut g = lock_recover(&pj_slot_sched_create);
                                    g.scheduled_error = Some(e);
                                }
                            }
                        } else {
                            ctrl_pj_sched_create.task_store.create_scheduled_task(
                                &title_from_prompt(&prompt),
                                &prompt,
                                Some(&cron),
                                TaskTrigger::Cron,
                                Some(&pid),
                                Some(preset.id()),
                            );
                            {
                                let mut g = lock_recover(&pj_slot_sched_create);
                                g.scheduled_error = None;
                            }
                            prompt_ent.update(app, |st, c| st.set_value("", window, c));
                        }
                    }
                }
                app.refresh_windows();
            }),
            // S7b: immediate delete (no confirm/undo in v1 — see
            // `ProjectsCallbacks::on_delete_scheduled`).
            on_delete_scheduled: Arc::new(move |task_id, app| {
                ctrl_pj_sched_delete.task_store.remove_task(&task_id);
                // S31: deleting the task loaded in the form exits
                // edit mode (its id no longer exists to save).
                {
                    let mut g = lock_recover(&pj_slot_sched_delete);
                    if g.editing_scheduled_id.as_deref() == Some(task_id.as_str()) {
                        g.editing_scheduled_id = None;
                        g.scheduled_error = None;
                    }
                }
                app.refresh_windows();
            }),
            on_scheduled_kind_change: Arc::new(move |kind, app| {
                let mut g = lock_recover(&pj_slot_sched_kind);
                g.scheduled_kind = kind;
                g.scheduled_error = None;
                drop(g);
                app.refresh_windows();
            }),
            on_scheduled_weekday_change: Arc::new(move |weekday, app| {
                let mut g = lock_recover(&pj_slot_sched_weekday);
                g.scheduled_weekday = weekday;
                g.scheduled_error = None;
                drop(g);
                app.refresh_windows();
            }),
            on_scheduled_preset_change: Arc::new(move |preset, app| {
                let mut g = lock_recover(&pj_slot_sched_preset);
                g.scheduled_preset = preset;
                g.scheduled_error = None;
                drop(g);
                app.refresh_windows();
            }),
            // S31: load the task into the scheduled form (prompt/time
            // entities + kind/weekday/preset chips) and record it as
            // the editing target; the submit handler branches on it.
            on_edit_scheduled: Arc::new(move |task_id, window, app| {
                let Some(task) = ctrl_pj_sched_edit
                    .task_store
                    .list_tasks()
                    .into_iter()
                    .find(|t| t.id == task_id)
                else {
                    app.refresh_windows();
                    return;
                };
                let prefill = scheduled_edit_prefill(&task);
                let (prompt_ent, time_ent) = {
                    let mut g = lock_recover(&pj_slot_sched_edit);
                    g.editing_scheduled_id = Some(task_id);
                    g.scheduled_kind = prefill.kind;
                    g.scheduled_weekday = prefill.weekday;
                    g.scheduled_preset = prefill.preset;
                    g.scheduled_error = None;
                    (g.scheduled_prompt.clone(), g.scheduled_time.clone())
                };
                prompt_ent.update(app, |st, c| st.set_value(&prefill.prompt, window, c));
                time_ent.update(app, |st, c| st.set_value(&prefill.time, window, c));
                app.refresh_windows();
            }),
            // S31: exit edit mode, restoring the untouched form.
            on_cancel_scheduled_edit: Arc::new(move |window, app| {
                let (prompt_ent, time_ent) = {
                    let mut g = lock_recover(&pj_slot_sched_cancel);
                    g.editing_scheduled_id = None;
                    g.scheduled_error = None;
                    g.scheduled_kind = ScheduleKind::EveryDay;
                    g.scheduled_weekday = 1;
                    g.scheduled_preset = SafetyPreset::Safe;
                    (g.scheduled_prompt.clone(), g.scheduled_time.clone())
                };
                prompt_ent.update(app, |st, c| st.set_value("", window, c));
                time_ent.update(app, |st, c| st.set_value("", window, c));
                app.refresh_windows();
            }),
            on_new_project: Arc::new(move |app| {
                let ctrl_new = ctrl_pj_new.clone();
                let slot_new = pj_slot_new.clone();
                crate::dialogs::run(
                    app,
                    || rfd::FileDialog::new().pick_folder(),
                    move |path, _app| {
                        let mut g = lock_recover(&slot_new);
                        match ctrl_new.create_project_from_folder(path) {
                            Ok(project) => {
                                g.selected_project_id = Some(project.id);
                                g.error = None;
                            }
                            Err(e) => {
                                g.error = Some(e);
                            }
                        }
                    },
                );
            }),
            on_preset_change: Arc::new(move |preset, app| {
                let mut g = lock_recover(&pj_slot_preset);
                g.preset = preset;
                g.form_error = None;
                drop(g);
                app.refresh_windows();
            }),
            on_start_job: Arc::new(move |window, app| {
                let (pid, prompt_ent, preset) = {
                    let g = lock_recover(&pj_slot_start);
                    (
                        effective_selected_id(
                            &ctrl_pj_start.projects_snapshot(),
                            g.selected_project_id.as_deref(),
                        ),
                        g.prompt.clone(),
                        g.preset,
                    )
                };
                let Some(pid) = pid else { return };
                let text = prompt_ent.read(app).value().to_string();
                let title = title_from_prompt(&text);
                let result = ctrl_pj_start.start_dispatch(&pid, &title, &text, Some(preset));
                let mut g = lock_recover(&pj_slot_start);
                match result {
                    Ok(_) => {
                        g.form_error = None;
                        g.show_new_job_form = false;
                        drop(g);
                        prompt_ent.update(app, |st, c| st.set_value("", window, c));
                    }
                    Err(e) => {
                        g.form_error = Some(e);
                        drop(g);
                    }
                }
                app.refresh_windows();
            }),
            on_open_help: {
                let help_slot = self.help_state.clone();
                let help_search_ent = self.help_search.clone();
                Arc::new(move |window, app| {
                    lock_recover(&help_slot).open = true;
                    let fh = help_search_ent.read(app).focus_handle(app);
                    fh.focus(window, app);
                    app.refresh_windows();
                })
            },
            // S5: the ONLY review wiring in the shell — thin slot
            // mutations + controller calls (async gate ops spawn on
            // the controller runtime, mirroring other callbacks).
            on_review_action: {
                let slot_r = self.projects_state.clone();
                let ctrl_r = ctrl.clone();
                Arc::new(move |action, window, app| {
                    match action {
                        ReviewUiAction::Open(id) => {
                            let fh = {
                                let mut g = lock_recover(&slot_r);
                                g.review_task_id = Some(id);
                                g.review_error = None;
                                g.annotation_target = None;
                                g.review_focus.clone()
                            };
                            // Focus the review root so Esc (shell capture handler)
                            // reaches us with no input focused.
                            if let Some(fh) = fh {
                                fh.focus(window, app);
                            }
                        }
                        ReviewUiAction::Close => {
                            let mut g = lock_recover(&slot_r);
                            g.review_task_id = None;
                            g.review_error = None;
                            g.annotation_target = None;
                        }
                        ReviewUiAction::OpenInHarness { conversation_id } => {
                            // Chat→terminal flip: point Harness at the job's actual git worktree,
                            // load its conversation messages into the Harness transcript, and switch route.
                            let wt_path = lock_recover(&slot_r)
                                .review_task_id
                                .as_deref()
                                .and_then(|tid| ctrl_r.review_worktree_path(tid));
                            if let Some(wt) = wt_path
                                && wt.is_dir()
                            {
                                ctrl_r.harness.set_workspace_root(wt);
                            }
                            ctrl_r.select_conversation(&conversation_id);
                            *write_recover(&ctrl_r.active_route) = AppRoute::Chat;
                            let _ = ctrl_r
                                .ui_tx
                                .send(UiNotification::Navigate(AppRoute::Chat));
                        }
                        ReviewUiAction::Line { path, line, side } => {
                            let existing = {
                                let g = lock_recover(&slot_r);
                                g.annotation_input.clone()
                            };
                            let ent = match existing {
                                Some(e) => e,
                                None => {
                                    let e = app.new(|cx_in| {
                                        InputState::new(window, cx_in)
                                            .placeholder(REVIEW_NOTE_PLACEHOLDER)
                                    });
                                    lock_recover(&slot_r).annotation_input = Some(e.clone());
                                    e
                                }
                            };
                            ent.update(app, |st, c| st.set_value("", window, c));
                            {
                                let mut g = lock_recover(&slot_r);
                                g.annotation_target = Some(AnnotationTarget { path, line, side });
                                g.review_error = None;
                            }
                            let fh = ent.read(app).focus_handle(app);
                            fh.focus(window, app);
                        }
                        ReviewUiAction::AddNote { task_id } => {
                            let (target, input_ent) = {
                                let g = lock_recover(&slot_r);
                                (g.annotation_target.clone(), g.annotation_input.clone())
                            };
                            if let (Some(t), Some(ent)) = (target, input_ent) {
                                let body = ent.read(app).value().to_string();
                                let result = ctrl_r.add_review_annotation(
                                    &task_id,
                                    Some(&t.path),
                                    Some(t.line),
                                    Some(&t.side),
                                    &body,
                                );
                                let mut g = lock_recover(&slot_r);
                                match result {
                                    Ok(_) => {
                                        g.annotation_target = None;
                                        g.review_error = None;
                                        drop(g);
                                        ent.update(app, |st, c| st.set_value("", window, c));
                                    }
                                    Err(e) => {
                                        g.review_error = Some(e);
                                    }
                                }
                            }
                        }
                        ReviewUiAction::Resolve(id) => {
                            let result = ctrl_r.remove_review_annotation(&id);
                            let mut g = lock_recover(&slot_r);
                            match result {
                                Ok(()) => g.review_error = None,
                                Err(e) => g.review_error = Some(e),
                            }
                        }
                        ReviewUiAction::Ask { task_id } => match ctrl_r.request_changes(&task_id) {
                            Ok(_) => {
                                let mut g = lock_recover(&slot_r);
                                g.review_task_id = None;
                                g.annotation_target = None;
                                g.review_error = None;
                            }
                            Err(e) => {
                                lock_recover(&slot_r).review_error = Some(e);
                            }
                        },
                        ReviewUiAction::Keep { task_id } => {
                            let ctrl_k = ctrl_r.clone();
                            let slot_k = slot_r.clone();
                            lock_recover(&slot_r).review_error = None;
                            ctrl_k.clone().runtime.spawn(async move {
                                let res = ctrl_k.keep_changes(&task_id).await;
                                let mut g = lock_recover(&slot_k);
                                match res {
                                    Ok(()) => {
                                        g.review_task_id = None;
                                        g.annotation_target = None;
                                        g.review_error = None;
                                    }
                                    Err(e) => g.review_error = Some(e),
                                }
                            });
                        }
                        ReviewUiAction::Undo { task_id } => {
                            let ctrl_u = ctrl_r.clone();
                            let slot_u = slot_r.clone();
                            lock_recover(&slot_r).review_error = None;
                            ctrl_u.clone().runtime.spawn(async move {
                                let res = ctrl_u.undo_worktree_changes(&task_id).await;
                                let mut g = lock_recover(&slot_u);
                                match res {
                                    Ok(()) => {
                                        g.review_task_id = None;
                                        g.annotation_target = None;
                                        g.review_error = None;
                                    }
                                    Err(e) => g.review_error = Some(e),
                                }
                            });
                        }
                        ReviewUiAction::Push { task_id } => {
                            let ctrl_p = ctrl_r.clone();
                            let slot_p = slot_r.clone();
                            lock_recover(&slot_r).review_error = None;
                            ctrl_p.clone().runtime.spawn(async move {
                                let res = ctrl_p.push_work_task(&task_id).await;
                                let mut g = lock_recover(&slot_p);
                                match res {
                                    Ok(()) => g.review_error = None,
                                    Err(e) => g.review_error = Some(e),
                                }
                            });
                        }
                        ReviewUiAction::CreatePr { task_id } => {
                            let ctrl_p = ctrl_r.clone();
                            let slot_p = slot_r.clone();
                            lock_recover(&slot_r).review_error = None;
                            ctrl_p.clone().runtime.spawn(async move {
                                let res = ctrl_p.create_pr_for_task(&task_id).await;
                                let mut g = lock_recover(&slot_p);
                                match res {
                                    Ok(_) => g.review_error = None,
                                    Err(e) => g.review_error = Some(e),
                                }
                            });
                        }
                        // S25: immediate cancel (no consent gate, sync —
                        // the handler's trailing refresh re-renders).
                        ReviewUiAction::CancelDispatch { task_id } => {
                            ctrl_r.cancel_dispatch(&task_id);
                        }
                    }
                    app.refresh_windows();
                })
            },
        };

        // S6b: palette activation — every action closes the palette
        // first, then runs through the same callbacks/state the screens
        // themselves use (ProjectsCallbacks for new/select project).
        let palette_on_activate: Arc<dyn Fn(PaletteAction, &mut Window, &mut App) + 'static> = {
            let slot_a = self.palette_state.clone();
            let ctrl_a = ctrl.clone();
            let pj_slot_a = self.projects_state.clone();
            let help_slot_a = self.help_state.clone();
            let help_search_a = self.help_search.clone();
            let on_new_project_a = projects_callbacks.on_new_project.clone();
            let on_select_project_a = projects_callbacks.on_select_project.clone();
            Arc::new(move |action, window, app| {
                lock_recover(&slot_a).open = false;
                match action {
                    PaletteAction::GotoRoute(route) => {
                        *write_recover(&ctrl_a.active_route) = route;
                    }
                    PaletteAction::NewProject => {
                        on_new_project_a(app);
                    }
                    PaletteAction::NewJob => {
                        *write_recover(&ctrl_a.active_route) = AppRoute::Projects;
                        let fh = {
                            let mut g = lock_recover(&pj_slot_a);
                            g.show_new_job_form = true;
                            g.prompt.read(app).focus_handle(app)
                        };
                        fh.focus(window, app);
                    }
                    PaletteAction::OpenHelp => {
                        lock_recover(&help_slot_a).open = true;
                        let fh = help_search_a.read(app).focus_handle(app);
                        fh.focus(window, app);
                    }
                    PaletteAction::OpenProject(pid) => {
                        *write_recover(&ctrl_a.active_route) = AppRoute::Projects;
                        on_select_project_a(pid, app);
                    }
                    PaletteAction::OpenReviewTask {
                        project_id,
                        task_id,
                    } => {
                        *write_recover(&ctrl_a.active_route) = AppRoute::Projects;
                        on_select_project_a(project_id, app);
                        let mut g = lock_recover(&pj_slot_a);
                        g.review_task_id = Some(task_id);
                        g.review_error = None;
                        g.annotation_target = None;
                    }
                    PaletteAction::OpenConversation(cid) => {
                        ctrl_a.select_conversation(&cid);
                    }
                    PaletteAction::OpenFile { project_id, path } => {
                        let root = ctrl_a
                            .projects_snapshot()
                            .into_iter()
                            .find(|p| p.id == project_id)
                            .map(|p| p.root_path);
                        if let Some(root) = root {
                            let root_path = std::path::PathBuf::from(&root);
                            ctrl_a.harness.set_workspace_root(root_path.clone());
                            ctrl_a
                                .harness
                                .open_file_preview(&join_relative(&root_path, &path));
                            *write_recover(&ctrl_a.active_route) = AppRoute::Harness;
                        }
                    }
                }
                app.refresh_windows();
            })
        };

        // Keyboard shortcut handler state clones
        let ctrl_kb = ctrl.clone();
        let search_kb = sidebar_search.clone();
        let projects_prompt_kb = lock_recover(&self.projects_state).prompt.clone();
        let browser_address_kb = lock_recover(&self.projects_state).browser_address.clone();
        let lb_kb = self.lightbox_image.clone();
        let pj_slot_esc = self.projects_state.clone();
        let ctx_kb = self.context_menu.clone();
        let auto_scroll_snapshot = lock_recover(&self.auto_scroll).clone();
        let auto_scroll_esc = self.auto_scroll.clone();
        let auto_scroll_down = self.auto_scroll.clone();
        let auto_scroll_down_run = self.auto_scroll_running.clone();
        let auto_scroll_down_lock = self.follow_lock.clone();
        let auto_scroll_move = self.auto_scroll.clone();
        let auto_scroll_up = self.auto_scroll.clone();
        let edit_kb = self.editing_message.clone();
        let ren_kb = self.renaming_conversation.clone();
        let help_kb = self.help_state.clone();
        let help_search_kb = self.help_search.clone();
        let survey_kb = self.survey_state.clone();
        let survey_esc_ctrl = self.ctrl.clone();
        let palette_kb = self.palette_state.clone();
        let palette_search_kb = self.palette_search.clone();
        let side_input_kb = self.side_chat_input.clone();
        let palette_activate_kb = palette_on_activate.clone();
        let composer_kb = composer.clone();
        let harness_prompt_kb = self.harness_prompt.clone();
        let harness_terminal_kb = self.harness_terminal.clone();
        let new_folder_kb = new_folder_input.clone();
        let settings_search_kb = self.settings_inputs.search.clone();
        let settings_session = self.settings_inputs.search_session.clone();

        let win_width_px = f32::from(bounds.size.width);
        if win_width_px < 760.0
            && (self.last_win_width_px == 0.0 || self.last_win_width_px >= 760.0)
        {
            if win_width_px < 760.0 && !self.ctrl.sidebar_collapsed.load(Ordering::SeqCst) {
                self.ctrl.sidebar_collapsed.store(true, Ordering::SeqCst);
                self.sidebar_auto_collapsed = true;
            }
        } else if self.last_win_width_px < 860.0
            && win_width_px >= 860.0
            && self.sidebar_auto_collapsed
        {
            self.ctrl.sidebar_collapsed.store(false, Ordering::SeqCst);
            self.sidebar_auto_collapsed = false;
        }
        if self.last_win_width_px != win_width_px && ctrl.composer_menu().is_some() {
            ctrl.set_composer_menu(None);
        }
        self.last_win_width_px = win_width_px;
        let compact_nav = active_route == AppRoute::Chat
            && crate::ui::chat::compact_nav(win_width_px, cur_geom.height);
        let agents_visible =
            active_route == AppRoute::Chat && super::agents::visible(&ctrl, win_width_px);
        let agents_panel = agents_visible.then(|| {
            super::agents::panel(&ctrl, &palette, win_width_px, &self.subagent_followup)
        });

        let sidebar_collapsed = self.ctrl.sidebar_collapsed.load(Ordering::SeqCst);
        let today_drawer_open = self.ctrl.today_drawer_open.load(Ordering::SeqCst);

        let inspecting = super::workspace::panel(active_route);
        let files_open = active_route == AppRoute::Harness
            && ctrl.harness.active_tab() == super::harness::HarnessTab::Files;
        if !files_open {
            ctrl.harness.exit_file_focus(window);
        }
        let file_focus = files_open && ctrl.harness.file_focus();
        let panel_width = if files_open {
            ctrl.harness
                .file_panel_width(win_width_px, self.workspace.expanded.load(Ordering::SeqCst))
        } else if inspecting {
            super::workspace::width(win_width_px, self.workspace.expanded.load(Ordering::SeqCst))
        } else {
            0.
        };
        let chat_visible = super::workspace::chat(active_route) && panel_width < win_width_px;
        let workspace_keys = self.workspace.clone();
        let sidebar_el = if compact_nav || inspecting || active_route == AppRoute::Settings {
            None
        } else if sidebar_collapsed || win_width_px < 600. || cur_geom.height < 480. {
            Some(render_collapsed_sidebar(&ctrl, &palette).into_any_element())
        } else {
            Some(
                render_sidebar(
                    &ctrl,
                    &palette,
                    &sidebar_search,
                    &new_folder_input,
                    folders_expanded,
                    help_open_snapshot,
                    renaming_snapshot.as_ref(),
                    &sidebar_callbacks,
                    cx,
                )
                .into_any_element(),
            )
        };

        let chat_el = if chat_visible {
            Some(
                render_chat(
                    &ctrl,
                    &palette,
                    &composer,
                    &expanded,
                    editing_snapshot.as_ref(),
                    &self.dynamic_ui_inputs,
                    &mut self.reply_review,
                    &chat_callbacks,
                    panel_width,
                    window,
                    cx,
                )
                .into_any_element(),
            )
        } else {
            None
        };
        let main_el = match active_route {
            AppRoute::Chat => div().into_any_element(),
            AppRoute::Today => render_today(&ctrl, &palette, cx).into_any_element(),
            AppRoute::Studio => render_studio(&ctrl, &palette, cx).into_any_element(),
            AppRoute::Harness => {
                // S16-editor: gated preview save. Spawns
                // `save_harness_file` (sandbox/size/containment/gate in
                // state.rs) on the ctrl runtime; success reloads the
                // harness preview, failure surfaces as a terminal line
                // (the preview has no review_error-style slot; the
                // terminal is the existing harness error surface and
                // `push_terminal_line` triggers a refresh).
                let ctrl_save = ctrl.clone();
                let harness_save = ctrl.harness.clone();
                let on_save_preview: Arc<dyn Fn(String, String, &mut Window, &mut App) + 'static> =
                    Arc::new(move |path, content, _window, _app| {
                        let ctrl_s = ctrl_save.clone();
                        let harness_s = harness_save.clone();
                        let path_buf = std::path::PathBuf::from(&path);
                        let rt_handle = ctrl_s.runtime.handle().clone();
                        rt_handle.spawn(async move {
                            match ctrl_s.save_harness_file(&path_buf, &content).await {
                                Ok(()) => harness_s.reload_preview_after_save(&path_buf, &content),
                                Err(e) => harness_s.push_terminal_line(e, true),
                            }
                        });
                    });
                render_harness(
                    &ctrl,
                    &ctrl.harness,
                    &palette,
                    &self.harness_prompt,
                    &self.harness_terminal,
                    &self.preview_editor,
                    on_save_preview,
                    on_tree_file_context_menu.clone(),
                    panel_width,
                    window,
                    cx,
                )
                .into_any_element()
            }
            AppRoute::Ledger => render_ledger(
                &ctrl,
                &palette,
                &expanded_runs,
                move |run_id| {
                    let mut guard = lock_recover(&expanded_runs_ref);
                    if !guard.remove(&run_id) {
                        guard.insert(run_id);
                    }
                },
                cx,
            )
            .into_any_element(),
            AppRoute::Projects => {
                let mut pj_guard = lock_recover(&self.projects_state);
                if pj_guard.review_focus.is_none() {
                    pj_guard.review_focus = Some(cx.focus_handle());
                }
                render_projects(
                    &ctrl,
                    &palette,
                    &pj_guard,
                    &projects_callbacks,
                    panel_width,
                    cx,
                )
                .into_any_element()
            }
            AppRoute::Settings => {
                let ctrl_back = ctrl.clone();
                let ctrl_jump_today = ctrl.clone();
                let ctrl_jump_studio = ctrl.clone();
                let ctrl_jump_ledger = ctrl.clone();
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(argb_to_hsla(palette.background))
                    .child(
                        div()
                            .w_full()
                            .px(px(GestuSpacing::LG))
                            .py(px(GestuSpacing::CONTROL))
                            .bg(argb_to_hsla(palette.surface_container_low))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(GestuSpacing::MD))
                            .child(
                                embossed_button(
                                    "settings-back-to-chat",
                                    "Back to Chat",
                                    Some(IconName::ArrowLeft),
                                    EmbossedVariant::Tonal,
                                    &palette,
                                    false,
                                )
                                .h(px(32.0))
                                .on_click(move |_, _, app| {
                                    *write_recover(&ctrl_back.active_route) = AppRoute::Chat;
                                    app.refresh_windows();
                                }),
                            )
                            .child(if win_width_px < 560.0 {
                                crate::ui::composer::settings_overflow_button(&ctrl, &palette)
                            } else {
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(settings_topbar_link(
                                        "settings-jump-today",
                                        "Today",
                                        IconName::CalendarDays,
                                        &palette,
                                        move |app| {
                                            *write_recover(&ctrl_jump_today.active_route) =
                                                AppRoute::Today;
                                            app.refresh_windows();
                                        },
                                    ))
                                    .child(settings_topbar_link(
                                        "settings-jump-studio",
                                        "Studio",
                                        IconName::Sparkles,
                                        &palette,
                                        move |app| {
                                            *write_recover(&ctrl_jump_studio.active_route) =
                                                AppRoute::Studio;
                                            app.refresh_windows();
                                        },
                                    ))
                                    .child(settings_topbar_link(
                                        "settings-jump-ledger",
                                        "Ledger",
                                        IconName::Activity,
                                        &palette,
                                        move |app| {
                                            *write_recover(&ctrl_jump_ledger.active_route) =
                                                AppRoute::Ledger;
                                            app.refresh_windows();
                                        },
                                    ))
                                    .into_any_element()
                            }),
                    )
                    .child(bar_hairline(&palette))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .child(render_settings(
                                &ctrl,
                                &palette,
                                &self.settings_inputs,
                                status_banner.as_deref(),
                                win_width_px,
                                window,
                                cx,
                            )),
                    )
                    .into_any_element()
            }
        };

        let main_el = if super::workspace::chat(active_route) {
            let available = if sidebar_el.is_none() {
                win_width_px
            } else if sidebar_collapsed || win_width_px < 600. || cur_geom.height < 480. {
                win_width_px - 52.
            } else {
                win_width_px - 264.
            };
            let selection = lock_recover(&self.projects_state)
                .selected_project_id
                .clone();
            let bar = self.workspace.bar(
                &ctrl,
                active_route,
                &palette,
                available,
                selection,
                &projects_callbacks,
            );
            let mut row = div()
                .w_full()
                .min_h_0()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_row()
                .overflow_hidden();
            if let Some(chat) = chat_el {
                row = row.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .overflow_hidden()
                        .child(chat),
                );
            }
            if inspecting {
                let panel = div()
                    .flex()
                    .flex_col()
                    .h_full()
                    .min_h_0()
                    .min_w_0()
                    .flex_shrink_0()
                    .w(px(panel_width))
                    .border_l_1()
                    .border_color(hairline(&palette))
                    .overflow_hidden()
                    .child(main_el);
                if files_open {
                    use gpui_kit::{Animation, AnimationExt};
                    row = row.child(panel.with_animation(
                        "files-slide",
                        Animation::new(std::time::Duration::from_millis(190)),
                        move |panel, t| panel.relative().left(px(panel_width * (1. - t).powi(3))),
                    ));
                } else {
                    row = row.child(panel);
                }
            }
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .min_w_0()
                .flex_1()
                .w_full()
                .when(!file_focus, |el| el.child(bar))
                .child(row)
                .into_any_element()
        } else {
            main_el
        };

        // Side Chat drawer requires >= 960px; Today right-side drawer requires >= 1180px
        let side_chat_el = if active_route == AppRoute::Chat && win_width_px >= 960.0 {
            crate::ui::side_chat::render_side_chat(&ctrl, &palette, &self.side_chat_input)
        } else {
            None
        };
        let today_drawer_el =
            if active_route == AppRoute::Chat && today_drawer_open && win_width_px >= 1180.0 {
                Some(render_today_drawer(&ctrl, &palette, cx))
            } else {
                None
            };

        // FirstNight Onboarding Overlay
        let show_onboarding = *lock_recover(&self.show_onboarding);
        let onboarding_el = if show_onboarding {
            let ob_step = *lock_recover(&self.onboarding_step);
            let ob_draft = lock_recover(&self.onboarding_draft).clone();
            let step_slot = self.onboarding_step.clone();
            let draft_slot = self.onboarding_draft.clone();
            let show_slot_skip = self.show_onboarding.clone();
            let show_slot_done = self.show_onboarding.clone();
            let ctrl_skip = ctrl.clone();
            let ctrl_done = ctrl.clone();
            let callbacks = OnboardingCallbacks {
                on_step_change: Arc::new(move |next_step, app| {
                    *lock_recover(&step_slot) = next_step;
                    app.refresh_windows();
                }),
                on_draft_change: Arc::new(move |next_draft, app| {
                    *lock_recover(&draft_slot) = next_draft;
                    app.refresh_windows();
                }),
                on_skip: Arc::new(move |app| {
                    ctrl_skip.settings.set_first_night_completed(true);
                    *lock_recover(&show_slot_skip) = false;
                    app.refresh_windows();
                }),
                on_complete: Arc::new(move |final_draft, app| {
                    ctrl_done.apply_onboarding(&final_draft);
                    *lock_recover(&show_slot_done) = false;
                    app.refresh_windows();
                }),
            };
            Some(
                div()
                    .id("onboarding-modal-overlay")
                    .absolute()
                    .inset_0()
                    .child(render_onboarding(ob_step, &ob_draft, &palette, &callbacks)),
            )
        } else {
            None
        };

        // Context Menu Overlay
        let ctx_menu_el = ctx_menu_snapshot.map(|menu| {
            render_context_menu_overlay(
                menu,
                bounds.size,
                &palette,
                &ctrl,
                self.context_menu.clone(),
                sidebar_callbacks.on_start_rename.clone(),
                chat_callbacks.on_start_edit.clone(),
            )
        });

        // Quota Lockout Dialog Overlay
        let quota_modal_el =
            quota_lockout.map(|info| render_quota_lockout_modal(info, &palette, &ctrl));

        // Full-size Image Lightbox Modal Overlay
        let lb_slot_close = self.lightbox_image.clone();
        let lb_slot_close_btn = self.lightbox_image.clone();
        let lightbox_el = lightbox_snapshot.map(|(label, img_h)| {
            modal_backdrop(&palette)
                .id("lightbox-backdrop")
                .flex()
                .items_center()
                .justify_center()
                .p(px(32.0))
                .on_click(move |_, _, app| {
                    *lock_recover(&lb_slot_close) = None;
                    app.refresh_windows();
                })
                .child(
                    card_plate(&palette)
                        .id("lightbox-card")
                        .max_w(px(900.0))
                        .max_h(px(700.0))
                        .rounded(px(GestuRadius::CARD))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .on_click(|_, _, app| {
                            app.stop_propagation();
                        })
                        .child(
                            div()
                                .px(px(14.0))
                                .py(px(10.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(label),
                                )
                                .child(
                                    embossed_button(
                                        "lightbox-close-btn",
                                        "Close (Esc)",
                                        Some(IconName::X),
                                        EmbossedVariant::Neutral,
                                        &palette,
                                        false,
                                    )
                                    .h(px(28.0))
                                    .px(px(10.0))
                                    .text_size(px(12.0))
                                    .on_click(move |_, _, app| {
                                        *lock_recover(&lb_slot_close_btn) = None;
                                        app.refresh_windows();
                                    }),
                                ),
                        )
                        .child(bar_hairline(&palette))
                        .child(
                            div()
                                .p(px(12.0))
                                .w(px(720.0))
                                .h(px(520.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    img(ImageSource::Image(img_h))
                                        .size_full()
                                        .object_fit(ObjectFit::Contain),
                                ),
                        ),
                )
        });

        // Global Approve Center: all queued consent requests on every route
        // except Chat (Chat renders its approval banners inline — mounting
        // this there too would double-render). The gate subscribe watchers
        // in state.rs already send UiNotification::Refresh on queue changes,
        // so this re-renders without extra wakeup wiring.
        let approve_center_el = if !chat_visible {
            render_approve_center(&ctrl, &palette, &self.plan_editor)
        } else {
            None
        };

        // Help overlay (S3d): `?` key / sidebar `?` / tip "Learn more".
        let help_slot_close = self.help_state.clone();
        let help_callbacks = HelpCallbacks {
            on_close: Arc::new(move |app| {
                lock_recover(&help_slot_close).open = false;
                app.refresh_windows();
            }),
        };
        let help_el = render_help_overlay(
            help_open_snapshot,
            &palette,
            &self.help_search,
            &help_query,
            &help_callbacks,
        );

        let survey_snapshot = lock_recover(&self.survey_state).clone();
        let survey_el = if survey_snapshot.open {
            let st_dismiss = self.survey_state.clone();
            let ctrl_dismiss = self.ctrl.clone();
            let st_dev = self.survey_state.clone();
            let st_tool = self.survey_state.clone();
            let st_job = self.survey_state.clone();
            let st_hes = self.survey_state.clone();
            let st_src = self.survey_state.clone();
            let st_back = self.survey_state.clone();
            let st_next = self.survey_state.clone();
            let st_submit = self.survey_state.clone();
            let inputs_submit = self.survey_inputs.clone();
            let ctrl_submit = self.ctrl.clone();
            let st_copy = self.survey_state.clone();
            let st_sub = self.survey_state.clone();
            let ctrl_sub = self.ctrl.clone();
            let st_plans = self.survey_state.clone();
            let ctrl_plans = self.ctrl.clone();

            let survey_callbacks = SurveyCallbacks {
                on_dismiss: Arc::new(move |app| {
                    if ctrl_dismiss.settings.survey_prompt_state()
                        != gestu_storage::SurveyPromptState::Completed
                    {
                        ctrl_dismiss
                            .settings
                            .set_survey_prompt_state(gestu_storage::SurveyPromptState::Dismissed);
                    }
                    lock_recover(&st_dismiss).open = false;
                    app.refresh_windows();
                }),
                on_toggle_device: Arc::new(move |val, app| {
                    lock_recover(&st_dev).toggle_device(&val);
                    app.refresh_windows();
                }),
                on_toggle_ai_tool: Arc::new(move |val, app| {
                    lock_recover(&st_tool).toggle_ai_tool(&val);
                    app.refresh_windows();
                }),
                on_select_job: Arc::new(move |val, app| {
                    lock_recover(&st_job).set_primary_job(&val);
                    app.refresh_windows();
                }),
                on_select_hesitation: Arc::new(move |val, app| {
                    lock_recover(&st_hes).set_hesitation(&val);
                    app.refresh_windows();
                }),
                on_select_source: Arc::new(move |val, app| {
                    lock_recover(&st_src).set_source(&val);
                    app.refresh_windows();
                }),
                on_back: Arc::new(move |app| {
                    let mut st = lock_recover(&st_back);
                    st.step = st.step.saturating_sub(1);
                    st.error = None;
                    app.refresh_windows();
                }),
                on_next: Arc::new(move |app| {
                    let mut st = lock_recover(&st_next);
                    if st.step + 1 < SURVEY_STEP_COUNT {
                        st.step += 1;
                    }
                    st.error = None;
                    app.refresh_windows();
                }),
                on_submit: Arc::new(move |app| {
                    let answers = {
                        let mut st = lock_recover(&st_submit);
                        if st.submitting {
                            return;
                        }
                        inputs_submit.read_into(&mut st.answers, app);
                        st.submitting = true;
                        st.error = None;
                        st.answers.clone()
                    };
                    ctrl_submit.submit_market_survey(answers);
                    app.refresh_windows();
                }),
                on_copy_code: Arc::new(move |code, app| {
                    app.write_to_clipboard(ClipboardItem::new_string(code));
                    lock_recover(&st_copy).copied = true;
                    app.refresh_windows();
                }),
                on_subscribe: Arc::new(move |billing, promo, app| {
                    lock_recover(&st_sub).open = false;
                    ctrl_sub.start_pro_checkout_with_promo(billing, promo);
                    app.refresh_windows();
                }),
                on_open_plans: Arc::new(move |app| {
                    lock_recover(&st_plans).open = false;
                    let _ = ctrl_plans.ui_tx.send(UiNotification::OpenPlans);
                    app.refresh_windows();
                }),
            };
            render_survey_overlay(
                &survey_snapshot,
                &palette,
                &self.survey_inputs,
                &survey_callbacks,
            )
        } else {
            None
        };

        // Command palette (S6b): Ctrl+K toggles; shell-owned search input.
        let palette_slot_close = self.palette_state.clone();
        let palette_callbacks = PaletteCallbacks {
            on_close: Arc::new(move |app| {
                lock_recover(&palette_slot_close).open = false;
                app.refresh_windows();
            }),
            on_activate: palette_on_activate.clone(),
        };
        let palette_el = render_palette_overlay(
            palette_open_snapshot,
            &palette,
            &self.palette_search,
            &palette_ranked,
            palette_selected,
            &palette_callbacks,
        );

        // Inline widgets are separate windows over the transcript: hide them while anything is
        // drawn over the chat (a menu, drawer or modal) so they never cover it.
        let widgets_covered = (agents_visible && !super::agents::docked(win_width_px))
            || ctx_menu_el.is_some()
            || quota_modal_el.is_some()
            || lightbox_el.is_some()
            || help_el.is_some()
            || survey_el.is_some()
            || palette_el.is_some()
            || side_chat_el.is_some()
            || onboarding_el.is_some()
            || today_drawer_el.is_some()
            || approve_center_el.is_some()
            || ctrl.composer_menu().is_some();

        // S4 defensive hide (render tail): snapshot only; the lock is
        // released immediately, never held across the frame build.
        let browser_open_now = lock_recover(&self.projects_state).browser_open;

        div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .font_family("Plus Jakarta Sans")
            .text_size(px(14.0 * ui_scale))
            .bg(argb_to_hsla(palette.background))
            .text_color(argb_to_hsla(palette.on_background))
            .capture_any_mouse_down(move |ev: &MouseDownEvent, window, app| {
                let mut guard = lock_recover(&auto_scroll_down);
                if ev.button == MouseButton::Middle {
                    if guard.is_some() {
                        *guard = None;
                    } else {
                        *guard = Some(AutoScrollState {
                            anchor: ev.position,
                            cursor: ev.position,
                            last_tick: Instant::now(),
                            middle_held: true,
                            dragged_while_held: false,
                        });
                        drop(guard);
                        schedule_auto_scroll_frame(
                            auto_scroll_down.clone(),
                            auto_scroll_down_run.clone(),
                            auto_scroll_down_lock.clone(),
                            window,
                        );
                    }
                    app.refresh_windows();
                    app.stop_propagation();
                    return;
                }
                if guard.is_some() {
                    *guard = None;
                    app.refresh_windows();
                    app.stop_propagation();
                }
            })
            .capture_any_mouse_up(move |ev: &MouseUpEvent, _, app| {
                if ev.button != MouseButton::Middle {
                    return;
                }
                let mut guard = lock_recover(&auto_scroll_up);
                if let Some(st) = guard.as_mut() {
                    st.middle_held = false;
                    if st.dragged_while_held {
                        *guard = None;
                        app.refresh_windows();
                    }
                }
            })
            .on_mouse_move(move |ev: &MouseMoveEvent, _, app| {
                let mut guard = lock_recover(&auto_scroll_move);
                if let Some(st) = guard.as_mut() {
                    let prev_dir = (
                        (f32::from(st.cursor.y) - f32::from(st.anchor.y)).abs()
                            > AUTO_SCROLL_DEADZONE_PX,
                        (f32::from(st.cursor.y) - f32::from(st.anchor.y)).signum() as i8,
                    );
                    st.cursor = ev.position;
                    let dx = f32::from(st.cursor.x) - f32::from(st.anchor.x);
                    let dy = f32::from(st.cursor.y) - f32::from(st.anchor.y);
                    if st.middle_held && (dx * dx + dy * dy).sqrt() > AUTO_SCROLL_DEADZONE_PX + 2.0
                    {
                        st.dragged_while_held = true;
                    }
                    let next_dir = (dy.abs() > AUTO_SCROLL_DEADZONE_PX, dy.signum() as i8);
                    if next_dir != prev_dir {
                        app.refresh_windows();
                    }
                }
            })
            .capture_key_down(move |ev: &KeyDownEvent, window, app| {
                let key = ev.keystroke.key.as_str();
                let ctrl_mod = ev.keystroke.modifiers.control;
                let shift_mod = ev.keystroke.modifiers.shift;
                let alt_mod = ev.keystroke.modifiers.alt;

                if *read_recover(&ctrl_kb.active_route) == AppRoute::Settings
                    && !lock_recover(&palette_kb).open
                    && !lock_recover(&help_kb).open
                {
                    let focus = settings_search_kb.read(app).focus_handle(app);
                    if ctrl_mod && key == "f" && !alt_mod {
                        focus.focus(window, app);
                        app.stop_propagation();
                        return;
                    }
                    if focus.is_focused(window) {
                        if key == "escape" {
                            *write_recover(&settings_session) = Default::default();
                            settings_search_kb.update(app, |s, c| s.set_value("", window, c));
                            window.blur(app);
                            app.refresh_windows();
                            app.stop_propagation();
                        } else if key == "enter" {
                            use crate::ui::settings::search;
                            let query = settings_search_kb.read(app).value().to_string();
                            let entries = search::build_settings_search_index(&ctrl_kb);
                            if let Some(hit) = search::search_settings(&entries, &query)
                                .into_iter()
                                .flat_map(|group| group.hits)
                                .next()
                            {
                                search::choose(
                                    &ctrl_kb,
                                    &settings_session,
                                    &settings_search_kb,
                                    &hit,
                                    window,
                                    app,
                                );
                            }
                            app.stop_propagation();
                        }
                        return;
                    }
                }

                // Question mark opens help, but never while typing: if any shell-owned
                // text input is focused (composer, searches, prompts,
                // terminal, folder rename-style inputs), let "?" type
                // normally by falling through without stop_propagation.
                // Same `is_focused` precedent as the Projects prompt guard
                // on the Ctrl+digit chords below.
                if key == "?" && !ctrl_mod && !alt_mod && !lock_recover(&survey_kb).open {
                    let any_input_focused =
                        composer_kb.read(app).focus_handle(app).is_focused(window)
                            || search_kb.read(app).focus_handle(app).is_focused(window)
                            || help_search_kb
                                .read(app)
                                .focus_handle(app)
                                .is_focused(window)
                            || palette_search_kb
                                .read(app)
                                .focus_handle(app)
                                .is_focused(window)
                            || harness_prompt_kb
                                .read(app)
                                .focus_handle(app)
                                .is_focused(window)
                            || harness_terminal_kb
                                .read(app)
                                .focus_handle(app)
                                .is_focused(window)
                            || projects_prompt_kb
                                .read(app)
                                .focus_handle(app)
                                .is_focused(window)
                            || browser_address_kb
                                .read(app)
                                .focus_handle(app)
                                .is_focused(window)
                            || new_folder_kb.read(app).focus_handle(app).is_focused(window)
                            || side_input_kb.read(app).focus_handle(app).is_focused(window)
                            || settings_search_kb
                                .read(app)
                                .focus_handle(app)
                                .is_focused(window);
                    if !any_input_focused {
                        lock_recover(&help_kb).open = true;
                        let fh = help_search_kb.read(app).focus_handle(app);
                        fh.focus(window, app);
                        app.refresh_windows();
                        app.stop_propagation();
                        return;
                    }
                }

                // S50 voice hotkey: F9 toggles the hands-free voice
                // conversation from any route (listen -> reply aloud ->
                // listen again). Bare F9 only — modified F9 falls through.
                if key == "f9" && !ctrl_mod && !alt_mod && !shift_mod {
                    ctrl_kb.toggle_voice_mode();
                    app.stop_propagation();
                    return;
                }

                // S6b palette keys: while the palette is open it consumes
                // only ↑/↓ (move), Enter (activate), Esc (close, in the Esc
                // chain below, order lightbox -> palette -> help) and
                // Ctrl+K (toggle, below). Every other key falls through:
                // typing reaches the palette search input and the route
                // chords still fire while the palette is open.
                if lock_recover(&palette_kb).open {
                    let palette_len = {
                        let q = palette_search_kb.read(app).value().to_string();
                        rank_entries(&q, lock_recover(&palette_kb).entries.clone()).len()
                    };
                    match key {
                        "up" | "arrowup" => {
                            let mut g = lock_recover(&palette_kb);
                            g.selected = step_selection(g.selected, palette_len, false);
                            drop(g);
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "down" | "arrowdown" => {
                            let mut g = lock_recover(&palette_kb);
                            g.selected = step_selection(g.selected, palette_len, true);
                            drop(g);
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "enter" if !shift_mod && !ctrl_mod && !alt_mod => {
                            let q = palette_search_kb.read(app).value().to_string();
                            let ranked =
                                rank_entries(&q, lock_recover(&palette_kb).entries.clone());
                            if !ranked.is_empty() {
                                let idx = lock_recover(&palette_kb).selected.min(ranked.len() - 1);
                                let action = ranked[idx].action.clone();
                                palette_activate_kb(action, window, app);
                            }
                            app.stop_propagation();
                            return;
                        }
                        _ => {}
                    }
                }

                if ctrl_mod && shift_mod && !alt_mod {
                    match key.to_ascii_lowercase().as_str() {
                        "t" => {
                            let cur_route = *read_recover(&ctrl_kb.active_route);
                            let cur_width = f32::from(window.bounds().size.width);
                            if cur_route == AppRoute::Chat && cur_width >= 1180.0 {
                                let prev = ctrl_kb.today_drawer_open.load(Ordering::SeqCst);
                                ctrl_kb.today_drawer_open.store(!prev, Ordering::SeqCst);
                            } else if cur_route == AppRoute::Today {
                                *write_recover(&ctrl_kb.active_route) = AppRoute::Chat;
                            } else {
                                *write_recover(&ctrl_kb.active_route) = AppRoute::Today;
                            }
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "c" => {
                            let selected =
                                gpui_kit::base::TextSelection::selected_text(window, app);
                            if !selected.is_empty() {
                                app.write_to_clipboard(ClipboardItem::new_string(selected));
                                app.stop_propagation();
                                return;
                            }
                        }
                        "v" => {
                            ctrl_kb.toggle_voice_mode();
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        _ => {}
                    }
                }

                if ctrl_mod && !alt_mod && !shift_mod {
                    // Route chords must not fire while typing in the
                    // Projects new-job prompt.
                    if matches!(key, "1" | "2" | "3" | "4" | "5" | "7")
                        && projects_prompt_kb
                            .read(app)
                            .focus_handle(app)
                            .is_focused(window)
                    {
                        return;
                    }
                    match key {
                        "1" => {
                            *write_recover(&ctrl_kb.active_route) = AppRoute::Chat;
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "2" => {
                            *write_recover(&ctrl_kb.active_route) = AppRoute::Today;
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "3" => {
                            *write_recover(&ctrl_kb.active_route) = AppRoute::Studio;
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "4" => {
                            let next = !super::agents::enabled(&ctrl_kb);
                            *write_recover(&ctrl_kb.active_route) = AppRoute::Chat;
                            super::agents::show(&ctrl_kb, next);
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        // S6a: Ctrl+5 -> Ledger (merged Activity+Usage).
                        // Ctrl+6 deliberately unbound (Settings is Ctrl+,).
                        "5" => {
                            *write_recover(&ctrl_kb.active_route) = AppRoute::Ledger;
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "7" => {
                            *write_recover(&ctrl_kb.active_route) = AppRoute::Projects;
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "b" => {
                            let cur_route = *read_recover(&ctrl_kb.active_route);
                            if matches!(cur_route, AppRoute::Settings | AppRoute::Harness) {
                                *write_recover(&ctrl_kb.active_route) = AppRoute::Chat;
                                ctrl_kb.sidebar_collapsed.store(false, Ordering::SeqCst);
                            } else {
                                let prev = ctrl_kb.sidebar_collapsed.load(Ordering::SeqCst);
                                ctrl_kb.sidebar_collapsed.store(!prev, Ordering::SeqCst);
                            }
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "." => {
                            if ctrl_kb.is_streaming.load(Ordering::SeqCst) {
                                ctrl_kb.stop_streaming();
                                app.refresh_windows();
                                app.stop_propagation();
                            }
                            return;
                        }
                        "n" => {
                            ctrl_kb.new_conversation();
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        ";" => {
                            // S9d: Ctrl+; toggles the side chat drawer.
                            let next = !ctrl_kb.side_chat_is_open();
                            ctrl_kb.side_chat_set_open(next);
                            if next {
                                let fh = side_input_kb.read(app).focus_handle(app);
                                fh.focus(window, app);
                            }
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "k" => {
                            // S6b: Ctrl+K toggles the command palette.
                            // Opening captures a fresh entry list, clears
                            // and focuses the palette search, and selects
                            // the first row; closing just hides it.
                            let was_open = lock_recover(&palette_kb).open;
                            if was_open {
                                lock_recover(&palette_kb).open = false;
                            } else {
                                let entries = build_palette_entries(&ctrl_kb);
                                {
                                    let mut g = lock_recover(&palette_kb);
                                    g.entries = entries;
                                    g.open = true;
                                    g.selected = 0;
                                }
                                palette_search_kb.update(app, |st, c| st.set_value("", window, c));
                                let fh = palette_search_kb.read(app).focus_handle(app);
                                fh.focus(window, app);
                            }
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "," => {
                            *write_recover(&ctrl_kb.active_route) = AppRoute::Settings;
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "c" => {
                            let selected =
                                gpui_kit::base::TextSelection::selected_text(window, app);
                            if !selected.is_empty() {
                                app.write_to_clipboard(ClipboardItem::new_string(selected));
                                app.stop_propagation();
                                return;
                            }
                        }
                        "v" => {
                            if let Some(clip) = app.read_from_clipboard() {
                                let mut attached_any = false;
                                for entry in &clip.entries {
                                    match entry {
                                        ClipboardEntry::Image(img) => {
                                            if ctrl_kb
                                                .add_attachment_from_image_bytes(
                                                    &img.bytes,
                                                    Some("clipboard-image.jpg".into()),
                                                )
                                                .is_ok()
                                            {
                                                attached_any = true;
                                            }
                                        }
                                        ClipboardEntry::ExternalPaths(paths) => {
                                            for p in paths.paths() {
                                                let ext = p
                                                    .extension()
                                                    .and_then(|e| e.to_str())
                                                    .unwrap_or("")
                                                    .to_ascii_lowercase();
                                                if matches!(
                                                    ext.as_str(),
                                                    "png" | "jpg" | "jpeg" | "webp" | "bmp"
                                                ) && ctrl_kb.add_attachment_from_path(p).is_ok()
                                                {
                                                    attached_any = true;
                                                }
                                            }
                                        }
                                        ClipboardEntry::String(_) => {}
                                    }
                                }
                                if attached_any {
                                    app.refresh_windows();
                                    app.stop_propagation();
                                }
                            }
                            return;
                        }
                        _ => {}
                    }
                }

                if key == "escape" {
                    if ctrl_kb.harness.file_focus() {
                        ctrl_kb.harness.exit_file_focus(window);
                        app.refresh_windows();
                        app.stop_propagation();
                        return;
                    }
                    // Esc must never dismiss a queued consent request: it
                    // resolves only via Approve/Deny or gate timeout
                    // (deny-by-timeout). Swallow Esc while the Approve
                    // Center is showing (non-Chat routes; Chat's banners
                    // are likewise gate-owned, not Esc-dismissible state).
                    if ctrl_kb.gates.pending_count() > 0
                        && *read_recover(&ctrl_kb.active_route) != AppRoute::Chat
                    {
                        app.stop_propagation();
                        return;
                    }
                    if workspace_keys.picking.swap(false, Ordering::SeqCst) {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if lock_recover(&auto_scroll_esc).take().is_some() {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if read_recover(&ctrl_kb.quota_lockout).is_some() {
                        ctrl_kb.dismiss_quota_lockout();
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if *read_recover(&ctrl_kb.active_route) == AppRoute::Chat
                        && ctrl_kb.home.expanded.swap(false, Ordering::Relaxed)
                    {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if ctrl_kb.composer_menu().is_some() {
                        ctrl_kb.set_composer_menu(None);
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if agents_visible && !super::agents::docked(win_width_px) {
                        super::agents::show(&ctrl_kb, false);
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if lock_recover(&lb_kb).take().is_some() {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if {
                        // Esc order: lightbox, then palette, then help,
                        // then menus/edits.
                        let mut p = lock_recover(&palette_kb);
                        let was_open = p.open;
                        if was_open {
                            p.open = false;
                        }
                        was_open
                    } {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if {
                        let mut h = lock_recover(&help_kb);
                        let was_open = h.open;
                        if was_open {
                            h.open = false;
                        }
                        was_open
                    } {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if {
                        let mut s = lock_recover(&survey_kb);
                        let was_open = s.open;
                        if was_open {
                            if survey_esc_ctrl.settings.survey_prompt_state()
                                != gestu_storage::SurveyPromptState::Completed
                            {
                                survey_esc_ctrl.settings.set_survey_prompt_state(
                                    gestu_storage::SurveyPromptState::Dismissed,
                                );
                            }
                            s.open = false;
                        }
                        was_open
                    } {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if lock_recover(&ctx_kb).take().is_some()
                        || lock_recover(&edit_kb).take().is_some()
                        || lock_recover(&ren_kb).take().is_some()
                    {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if read_recover(&ctrl_kb.is_speaking_msg_id).is_some() {
                        ctrl_kb.stop_speaking();
                        ctrl_kb.resume_voice_listening();
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if {
                        // Esc leaves an open job review back to the Projects list —
                        // the header pill is the mouse path, this is the keyboard one.
                        let mut g = lock_recover(&pj_slot_esc);
                        let was_open = g.review_task_id.is_some();
                        if was_open {
                            g.review_task_id = None;
                            g.review_error = None;
                            g.annotation_target = None;
                        }
                        was_open
                    } {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if super::workspace::panel(*read_recover(&ctrl_kb.active_route)) {
                        *write_recover(&ctrl_kb.active_route) = AppRoute::Chat;
                        workspace_keys.expanded.store(false, Ordering::SeqCst);
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if ctrl_kb.is_streaming.load(Ordering::SeqCst) {
                        ctrl_kb.stop_streaming();
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if !gpui_kit::base::TextSelection::selected_text(window, app).is_empty()
                    {
                        gpui_kit::base::TextSelection::clear(window, app);
                        app.refresh_windows();
                        app.stop_propagation();
                    }
                }
            })
            .when_some(sidebar_el, |el, sb| el.child(sb))
            // Approve Center sits above the active route (all routes but Chat,
            // where chat banners already render the queues) so a pending
            // consent request is visible and answerable from anywhere.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .when_some(approve_center_el, |el, center| el.child(center))
                    .child(main_el),
            )
            .when_some(agents_panel, |el, panel| el.child(panel))
            .when_some(today_drawer_el, |el, drawer| el.child(drawer))
            .when_some(side_chat_el, |el, side| el.child(side))
            // Click-away layer for the composer pickers; the picker itself floats above it.
            .when(ctrl.composer_menu().is_some(), |el| {
                let c_close = ctrl.clone();
                el.child(
                    div()
                        .id("composer-menu-backdrop")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(MouseButton::Left, move |_, _, app| {
                            c_close.set_composer_menu(None);
                            app.refresh_windows();
                        }),
                )
            })
            .when_some(ctx_menu_el, |el, menu| el.child(menu))
            .when_some(quota_modal_el, |el, modal| el.child(modal))
            .when_some(lightbox_el, |el, modal| el.child(modal))
            .when_some(help_el, |el, modal| el.child(modal))
            .when_some(survey_el, |el, modal| el.child(modal))
            .when_some(palette_el, |el, modal| el.child(modal))
            .when_some(onboarding_el, |el, modal| el.child(modal))
            .when_some(auto_scroll_snapshot.as_ref(), |el, st| {
                el.child(render_auto_scroll_anchor(st, &palette))
            })
            // Last in the frame: tells the inline-widget host which widgets were drawn and where.
            // S4: the browser pane flushes alongside it, under the same
            // covered rule (widgets_covered already includes the help
            // overlay, menus, modals and the approve center). When the
            // Browser view is closed, also issue the explicit hide every
            // frame (idempotent UI-side) so a missed empty-frame flush
            // can never leave the native pane stranded. S4b: while
            // popped AND open this hide is not issued (the popped
            // window stays); every close path (toggle/pick) docks
            // before hiding, and project switch docks without hiding.
            .child(
                gpui_kit::canvas(
                    move |_, window, _| {
                        crate::browser_pane::record_owner(window);
                        crate::inline_widget::end_frame(widgets_covered);
                        if !browser_open_now && !crate::browser_pane::is_agent_active() {
                            crate::browser_pane::hide();
                        }
                        crate::browser_pane::end_frame(widgets_covered);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
    }
}

fn render_quota_lockout_modal(
    info: QuotaLockoutInfo,
    palette: &GestuPalette,
    ctrl: &Arc<AppController>,
) -> impl IntoElement {
    let sem = GestuSemantics::for_palette(palette);
    let title = if info.is_free_tier {
        "Gestu Cloud limit reached"
    } else {
        "Monthly Pro allowance reached"
    };
    let reset_text = info.resets_at.and_then(|ms| {
        DateTime::from_timestamp_millis(ms).map(|dt| {
            let local: DateTime<Local> = dt.into();
            format!("Resets around {}", local.format("%Y-%m-%d %H:%M"))
        })
    });
    let ctrl_dismiss_bg = ctrl.clone();
    let ctrl_dismiss_btn = ctrl.clone();
    let ctrl_settings = ctrl.clone();

    modal_backdrop(palette)
        .id("quota-modal-backdrop")
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .on_click(move |_, _, app| {
            ctrl_dismiss_bg.dismiss_quota_lockout();
            app.refresh_windows();
        })
        .child(
            callout_shell(CalloutTone::Warning, palette)
                .id("quota-modal-card")
                .w(px(460.0))
                .p(px(20.0))
                .rounded(px(GestuRadius::CARD))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .on_click(|_, _, app| app.stop_propagation())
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
                                .rounded(px(GestuRadius::CONTROL))
                                .bg(argb_alpha(
                                    sem.status_warn,
                                    if palette.dark { 0.20 } else { 0.16 },
                                ))
                                .border_1()
                                .border_color(argb_alpha(sem.status_warn, 0.44))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(
                                    IconName::TriangleAlert,
                                    px(16.0),
                                    argb_to_hsla(sem.status_warn),
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(16.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(20.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(info.message),
                )
                .when_some(reset_text, |el, rt| {
                    el.child(
                        recessed_well(palette)
                            .px(px(10.0))
                            .py(px(6.0))
                            .font_family("JetBrains Mono")
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(sem.status_warn))
                            .child(rt),
                    )
                })
                .child(
                    div()
                        .pt(px(6.0))
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            embossed_button(
                                "quota-dismiss-btn",
                                "Dismiss",
                                None,
                                EmbossedVariant::Neutral,
                                palette,
                                false,
                            )
                            .on_click(move |_, _, app| {
                                ctrl_dismiss_btn.dismiss_quota_lockout();
                                app.refresh_windows();
                            }),
                        )
                        .child(
                            embossed_button(
                                "quota-open-settings-btn",
                                "Use Another Model",
                                Some(IconName::Settings2),
                                EmbossedVariant::Primary,
                                palette,
                                false,
                            )
                            .on_click(move |_, _, app| {
                                ctrl_settings.dismiss_quota_lockout();
                                *write_recover(&ctrl_settings.active_settings_section) =
                                    SettingsSection::Services;
                                *write_recover(&ctrl_settings.active_route) = AppRoute::Settings;
                                app.refresh_windows();
                            }),
                        ),
                ),
        )
}

fn compute_context_menu_origin(
    pos: Point<Pixels>,
    win_size: gpui_kit::Size<Pixels>,
    menu_w: f32,
    menu_h: f32,
) -> (f32, f32) {
    let max_x = (f32::from(win_size.width) - menu_w - 8.0).max(8.0);
    let max_y = (f32::from(win_size.height) - menu_h - 8.0).max(8.0);
    (
        f32::from(pos.x).clamp(8.0, max_x),
        f32::from(pos.y).clamp(8.0, max_y),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_context_menu_overlay(
    menu: ActiveContextMenu,
    win_size: gpui_kit::Size<Pixels>,
    palette: &GestuPalette,
    ctrl: &Arc<AppController>,
    menu_slot: Arc<Mutex<Option<ActiveContextMenu>>>,
    on_start_rename: StartRenameFn,
    on_start_edit: StartEditFn,
) -> impl IntoElement {
    let line = hairline(palette);
    let sidebar_folders = match &menu.kind {
        ContextMenuKind::SidebarConversation { .. } => Some(ctrl.folders()),
        _ => None,
    };
    let local_file_meta = match &menu.kind {
        ContextMenuKind::LocalFile { path, .. } => {
            let is_dir = path.is_dir();
            let norm_path = crate::ui::file_paths::normalize_windows_path(path);
            Some((is_dir, norm_path))
        }
        _ => None,
    };

    let (menu_w, menu_h) = match &menu.kind {
        ContextMenuKind::LocalFile { selected_text, .. } => {
            let (is_dir, norm_path) = local_file_meta
                .as_ref()
                .expect("local_file_meta initialized for LocalFile");
            let show_folder_location = *is_dir && !crate::ui::file_paths::is_drive_root(norm_path);
            let items = if !*is_dir || show_folder_location {
                3usize
            } else {
                2usize
            } + usize::from(selected_text.is_some());
            let dividers = 2usize + usize::from(selected_text.is_some());
            (
                244.0,
                16.0 + 28.0 + (items as f32) * 32.0 + (dividers as f32) * 9.0,
            )
        }
        ContextMenuKind::SidebarConversation { folder_id, .. } => {
            let folder_count = sidebar_folders.as_ref().map_or(0, |fs| fs.len().min(6));
            let has_folder_section = folder_count > 0 || folder_id.is_some();
            let items = 4usize + usize::from(folder_id.is_some()) + folder_count;
            let dividers = if has_folder_section { 2usize } else { 0usize };
            (
                210.0,
                16.0 + (items as f32) * 32.0 + (dividers as f32) * 9.0,
            )
        }
        ContextMenuKind::ChatMessage {
            role,
            selected_text,
            ..
        } => {
            let items = 2usize
                + usize::from(selected_text.is_some())
                + usize::from(matches!(role, ChatRole::User | ChatRole::Assistant));
            (210.0, 16.0 + (items as f32) * 32.0)
        }
    };
    let (left_px, top_px) = compute_context_menu_origin(menu.position, win_size, menu_w, menu_h);

    let dismiss_bg = menu_slot.clone();
    let dismiss_right = menu_slot.clone();

    let mut card = card_plate(palette)
        .id("ctx-menu-card")
        .absolute()
        .left(px(left_px))
        .top(px(top_px))
        .w(px(menu_w))
        .p(px(5.0))
        .rounded(px(GestuRadius::CONTROL))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_click(|_, _, app| app.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, app| app.stop_propagation());

    match menu.kind {
        ContextMenuKind::SidebarConversation {
            id,
            title,
            is_pinned,
            folder_id,
        } => {
            let m1 = menu_slot.clone();
            let id1 = id.clone();
            let t1 = title.clone();
            card = card.child(ctx_menu_item(
                SharedString::from("ctx-ren"),
                Some(IconName::Pencil),
                "Rename",
                false,
                palette,
                move |w, app| {
                    *lock_recover(&m1) = None;
                    on_start_rename(id1.clone(), t1.clone(), w, app);
                },
            ));

            let m2 = menu_slot.clone();
            let c2 = ctrl.clone();
            let id2 = id.clone();
            card = card.child(ctx_menu_item(
                SharedString::from("ctx-pin"),
                Some(if is_pinned {
                    IconName::PinOff
                } else {
                    IconName::Pin
                }),
                if is_pinned { "Unpin" } else { "Pin to top" },
                false,
                palette,
                move |_, app| {
                    *lock_recover(&m2) = None;
                    c2.toggle_pin_conversation(&id2);
                    app.refresh_windows();
                },
            ));

            let folders = sidebar_folders.unwrap_or_default();
            if !folders.is_empty() || folder_id.is_some() {
                card = card.child(div().w_full().h(px(1.0)).my(px(2.0)).bg(line));
                if folder_id.is_some() {
                    let mf = menu_slot.clone();
                    let cf = ctrl.clone();
                    let idf = id.clone();
                    card = card.child(ctx_menu_item(
                        SharedString::from("ctx-folder-clear"),
                        Some(IconName::Folder),
                        "Remove from folder",
                        false,
                        palette,
                        move |_, app| {
                            *lock_recover(&mf) = None;
                            cf.set_conversation_folder(&idf, None);
                            app.refresh_windows();
                        },
                    ));
                }
                for f in folders.into_iter().take(6) {
                    let mf = menu_slot.clone();
                    let cf = ctrl.clone();
                    let idf = id.clone();
                    let fid = f.id.clone();
                    let is_cur = folder_id.as_deref() == Some(f.id.as_str());
                    let label = if is_cur {
                        format!("✓ Folder: {}", f.name)
                    } else {
                        format!("Move to: {}", f.name)
                    };
                    card = card.child(ctx_menu_item_owned(
                        SharedString::from(format!("ctx-folder-{}", f.id)),
                        Some(IconName::Folder),
                        label,
                        false,
                        palette,
                        move |_, app| {
                            *lock_recover(&mf) = None;
                            cf.set_conversation_folder(&idf, Some(&fid));
                            app.refresh_windows();
                        },
                    ));
                }
                card = card.child(div().w_full().h(px(1.0)).my(px(2.0)).bg(line));
            }

            let m3 = menu_slot.clone();
            let c3 = ctrl.clone();
            let id3 = id.clone();
            let t3 = title.clone();
            card = card.child(ctx_menu_item(
                SharedString::from("ctx-exp"),
                Some(IconName::Download),
                "Export Markdown...",
                false,
                palette,
                move |_, app| {
                    *lock_recover(&m3) = None;
                    export_conversation_with_dialog(&c3, &id3, &t3, app);
                    app.refresh_windows();
                },
            ));

            let m4 = menu_slot.clone();
            let c4 = ctrl.clone();
            card = card.child(ctx_menu_item(
                SharedString::from("ctx-del"),
                Some(IconName::Trash),
                "Delete",
                true,
                palette,
                move |_, app| {
                    *lock_recover(&m4) = None;
                    c4.delete_conversation_with_undo(&id);
                    app.refresh_windows();
                },
            ));
        }
        ContextMenuKind::LocalFile {
            path,
            selected_text,
        } => {
            let (is_dir, norm_path) = local_file_meta
                .expect("local_file_meta initialized for LocalFile");
            let file_label = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| norm_path.clone());

            card = card
                .child(
                    div()
                        .w_full()
                        .px(px(9.0))
                        .py(px(5.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .child(icon(
                                    if is_dir {
                                        IconName::Folder
                                    } else {
                                        IconName::FileText
                                    },
                                    px(13.5),
                                    argb_to_hsla(if is_dir {
                                        palette.primary
                                    } else {
                                        palette.on_surface_variant
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family("JetBrains Mono")
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(file_label),
                        ),
                )
                .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(line));

            if !is_dir {
                let m_open = menu_slot.clone();
                let p_open = path.clone();
                card = card.child(ctx_menu_item(
                    SharedString::from("ctx-file-open"),
                    Some(IconName::ExternalLink),
                    "Open file",
                    false,
                    palette,
                    move |_, app| {
                        *lock_recover(&m_open) = None;
                        let _ = crate::ui::file_paths::open_path_default(&p_open);
                        app.refresh_windows();
                    },
                ));

                let m_rev = menu_slot.clone();
                let p_rev = path.clone();
                card = card.child(ctx_menu_item(
                    SharedString::from("ctx-file-reveal"),
                    Some(IconName::FolderOpen),
                    "Open file location",
                    false,
                    palette,
                    move |_, app| {
                        *lock_recover(&m_rev) = None;
                        let _ = crate::ui::file_paths::reveal_in_explorer(&p_rev);
                        app.refresh_windows();
                    },
                ));
            } else {
                let m_open = menu_slot.clone();
                let p_open = path.clone();
                card = card.child(ctx_menu_item(
                    SharedString::from("ctx-file-open"),
                    Some(IconName::FolderOpen),
                    "Open folder",
                    false,
                    palette,
                    move |_, app| {
                        *lock_recover(&m_open) = None;
                        let _ = crate::ui::file_paths::open_path_default(&p_open);
                        app.refresh_windows();
                    },
                ));

                if !crate::ui::file_paths::is_drive_root(&norm_path) {
                    let m_rev = menu_slot.clone();
                    let p_rev = path.clone();
                    card = card.child(ctx_menu_item(
                        SharedString::from("ctx-file-reveal"),
                        Some(IconName::ExternalLink),
                        "Open folder location",
                        false,
                        palette,
                        move |_, app| {
                            *lock_recover(&m_rev) = None;
                            let _ = crate::ui::file_paths::reveal_in_explorer(&p_rev);
                            app.refresh_windows();
                        },
                    ));
                }
            }

            let m_copy_path = menu_slot.clone();
            card = card
                .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(line))
                .child(ctx_menu_item(
                    SharedString::from("ctx-file-copy-path"),
                    Some(IconName::Copy),
                    "Copy path",
                    false,
                    palette,
                    move |_, app| {
                        *lock_recover(&m_copy_path) = None;
                        app.write_to_clipboard(ClipboardItem::new_string(norm_path.clone()));
                        app.refresh_windows();
                    },
                ));

            if let Some(sel) = selected_text {
                let m_sel = menu_slot.clone();
                card = card
                    .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(line))
                    .child(ctx_menu_item(
                        SharedString::from("ctx-file-copy-sel"),
                        Some(IconName::Copy),
                        "Copy selection",
                        false,
                        palette,
                        move |_, app| {
                            *lock_recover(&m_sel) = None;
                            app.write_to_clipboard(ClipboardItem::new_string(sel.clone()));
                            app.refresh_windows();
                        },
                    ));
            }
        }
        ContextMenuKind::ChatMessage {
            index,
            role,
            text,
            is_error,
            selected_text,
        } => {
            if let Some(sel) = selected_text {
                let m_sel = menu_slot.clone();
                card = card.child(ctx_menu_item(
                    SharedString::from("ctx-msg-copy-sel"),
                    Some(IconName::Copy),
                    "Copy selection",
                    false,
                    palette,
                    move |_, app| {
                        *lock_recover(&m_sel) = None;
                        app.write_to_clipboard(ClipboardItem::new_string(sel.clone()));
                        app.refresh_windows();
                    },
                ));
            }

            let m1 = menu_slot.clone();
            let copy_txt = text.clone();
            card = card.child(ctx_menu_item(
                SharedString::from("ctx-msg-copy"),
                Some(IconName::Copy),
                "Copy message",
                false,
                palette,
                move |_, app| {
                    *lock_recover(&m1) = None;
                    app.write_to_clipboard(ClipboardItem::new_string(copy_txt.clone()));
                    app.refresh_windows();
                },
            ));

            if role == ChatRole::User {
                let m2 = menu_slot.clone();
                let edit_txt = text.clone();
                card = card.child(ctx_menu_item(
                    SharedString::from("ctx-msg-edit"),
                    Some(IconName::Pencil),
                    "Edit & Resend",
                    false,
                    palette,
                    move |w, app| {
                        *lock_recover(&m2) = None;
                        on_start_edit(index, edit_txt.clone(), w, app);
                    },
                ));
            } else if role == ChatRole::Assistant {
                let m2 = menu_slot.clone();
                let c2 = ctrl.clone();
                card = card.child(ctx_menu_item(
                    SharedString::from("ctx-msg-regen"),
                    Some(IconName::RotateCcw),
                    if is_error { "Retry turn" } else { "Regenerate" },
                    false,
                    palette,
                    move |_, app| {
                        *lock_recover(&m2) = None;
                        if is_error {
                            c2.retry_failed_message(index);
                        } else {
                            c2.regenerate_assistant_message(index);
                        }
                        app.refresh_windows();
                    },
                ));
            }

            let m3 = menu_slot.clone();
            let c3 = ctrl.clone();
            card = card.child(ctx_menu_item(
                SharedString::from("ctx-msg-branch"),
                Some(IconName::GitBranch),
                "Branch from here",
                false,
                palette,
                move |_, app| {
                    *lock_recover(&m3) = None;
                    c3.branch_conversation_from(index);
                    app.refresh_windows();
                },
            ));
        }
    }

    div()
        .id("ctx-menu-backdrop")
        .absolute()
        .inset_0()
        .on_click(move |_, _, app| {
            *lock_recover(&dismiss_bg) = None;
            app.refresh_windows();
        })
        .on_mouse_down(MouseButton::Right, move |_, _, app| {
            *lock_recover(&dismiss_right) = None;
            app.refresh_windows();
        })
        .child(card)
}

fn ctx_menu_item(
    id: SharedString,
    icon_name: Option<IconName>,
    label: &'static str,
    danger: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    ctx_menu_item_owned(id, icon_name, label.to_string(), danger, palette, on_click)
}

fn ctx_menu_item_owned(
    id: SharedString,
    icon_name: Option<IconName>,
    label: String,
    danger: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let fg = if danger {
        argb_to_hsla(palette.error)
    } else {
        argb_to_hsla(palette.on_background)
    };
    let icon_fg = if danger {
        argb_to_hsla(palette.error)
    } else {
        argb_to_hsla(palette.on_surface_variant)
    };
    let hover_bg = if danger {
        argb_alpha(palette.error_container, 0.7)
    } else {
        argb_alpha(palette.on_background, 0.08)
    };
    let active_bg = if danger {
        argb_alpha(palette.error_container, 0.92)
    } else {
        argb_alpha(palette.on_background, 0.14)
    };
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(9.0))
        .py(px(6.0))
        .rounded(px(GestuRadius::SMALL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .text_size(px(12.5))
        .text_color(fg)
        .on_click(move |_, window, app| on_click(window, app))
        .when_some(icon_name, |el, ic| {
            el.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(ic, px(13.5), icon_fg)),
            )
        })
        .child(div().flex_1().min_w_0().truncate().child(label))
}

fn settings_topbar_link(
    id: &'static str,
    label: &'static str,
    ic: IconName,
    palette: &GestuPalette,
    on_press: impl Fn(&mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    embossed_button(id, label, Some(ic), EmbossedVariant::Neutral, palette, false)
        .h(px(32.0))
        .px(px(11.0))
        .text_size(px(12.0))
        .on_click(move |_, _, app| on_press(app))
}

#[cfg(test)]
mod auto_scroll_tests {
    use super::*;

    #[test]
    fn middle_click_auto_scroll_respects_deadzone_direction_and_acceleration() {
        let dt = 1.0 / 60.0;
        assert_eq!(auto_scroll_axis_delta(0.0, dt), 0.0);
        assert_eq!(auto_scroll_axis_delta(12.0, dt), 0.0);
        assert_eq!(auto_scroll_axis_delta(-11.9, dt), 0.0);

        // Moving cursor below anchor (+offset) produces negative delta (scroll down in GPUI).
        let slow_down = auto_scroll_axis_delta(32.0, dt);
        let fast_down = auto_scroll_axis_delta(160.0, dt);
        assert!(slow_down < 0.0);
        assert!(fast_down < slow_down * 4.0);

        // Moving cursor above anchor (-offset) produces symmetric positive delta (scroll up).
        let slow_up = auto_scroll_axis_delta(-32.0, dt);
        assert!((slow_up + slow_down).abs() < 1e-5);

        // Speed is capped cleanly at 3600 px/s.
        let max_step = auto_scroll_axis_delta(10_000.0, dt);
        assert!((max_step - (-3_600.0 * dt)).abs() < 1e-3);
    }

    #[test]
    fn context_menu_origin_clamps_to_viewport_edges() {
        let win = gpui_kit::size(px(1200.0), px(800.0));

        // Interior click stays at exact cursor position.
        assert_eq!(
            compute_context_menu_origin(point(px(300.0), px(250.0)), win, 244.0, 180.0),
            (300.0, 250.0)
        );

        // Right-docked Files drawer click clamps so a 244 px menu stays 8 px inside right edge.
        assert_eq!(
            compute_context_menu_origin(point(px(1150.0), px(200.0)), win, 244.0, 180.0),
            (1200.0 - 244.0 - 8.0, 200.0)
        );

        // Bottom-right corner clamps both X and Y with 8 px margin.
        assert_eq!(
            compute_context_menu_origin(point(px(1195.0), px(790.0)), win, 244.0, 180.0),
            (1200.0 - 244.0 - 8.0, 800.0 - 180.0 - 8.0)
        );

        // Top-left edge clamps up to 8 px padding.
        assert_eq!(
            compute_context_menu_origin(point(px(0.0), px(3.0)), win, 210.0, 150.0),
            (8.0, 8.0)
        );

        // Tiny window smaller than menu never panics and pins safely to (8, 8).
        let tiny = gpui_kit::size(px(160.0), px(100.0));
        assert_eq!(
            compute_context_menu_origin(point(px(120.0), px(80.0)), tiny, 244.0, 180.0),
            (8.0, 8.0)
        );
    }
}
