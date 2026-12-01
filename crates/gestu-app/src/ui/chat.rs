use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use chrono::Timelike as _;
use gestu_llm::pricing::{estimate_cost_usd, format_cost_usd};
use gestu_storage::models::{ChatMessage, ChatRole, CreatedFile, MessagePart, ThemeMode};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    ClipboardItem, Entity, FontWeight, ImageSource, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, Pixels, Point, SharedString, StatefulInteractiveElement, Styled,
    StyledImage as _, Window, div, img, prelude::FluentBuilder as _, px,
};

use crate::state::{AppController, AppRoute, SettingsSection};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::dynamic_ui::DynamicUiContext;
use crate::ui::markdown::render_markdown_with_ui;

pub type StartEditFn = Arc<dyn Fn(usize, String, &mut Window, &mut gpui_kit::App) + 'static>;
pub type OpenImagePreviewFn =
    Arc<dyn Fn(String, Arc<gpui_kit::Image>, &mut gpui_kit::App) + 'static>;
pub type OpenChatContextMenuFn =
    Arc<dyn Fn(Point<Pixels>, usize, String, ChatRole, String, bool, &mut gpui_kit::App) + 'static>;

pub struct ChatCallbacks {
    pub on_toggle_reasoning: Arc<dyn Fn(String) + 'static>,
    pub on_start_edit: StartEditFn,
    pub on_commit_edit: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_cancel_edit: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_open_image_preview: OpenImagePreviewFn,
    pub on_open_context_menu: OpenChatContextMenuFn,
}

struct PendingAttachmentView {
    index: usize,
    label: String,
    image: Option<Arc<gpui_kit::Image>>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_chat(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    composer: &Entity<TextareaState>,
    expanded_reasoning: &HashSet<String>,
    editing_message: Option<&(usize, Entity<InputState>)>,
    dynamic_ui_inputs: &Arc<Mutex<HashMap<String, Entity<InputState>>>>,
    callbacks: &ChatCallbacks,
    window: &mut Window,
    cx_app: &mut gpui_kit::App,
) -> impl IntoElement {
    let (provider_name, model_name) = ctrl.active_provider_label();
    let messages = Arc::clone(&*ctrl.chat_messages.read().expect("msgs"));
    let total_privacy = ctrl.settings.total_privacy_mode();
    let full_access = ctrl.settings.is_full_access_mode();
    let dry_run = ctrl.settings.dry_run_mode();
    let show_thinking = ctrl.settings.show_thinking_in_chat();
    let show_tool_runs = ctrl.settings.show_tool_runs_in_chat();
    let show_stats = ctrl.settings.show_response_stats_in_chat();
    let speaking_id = ctrl.is_speaking_msg_id.read().expect("spk").clone();
    let is_dictating = ctrl.is_dictating.load(Ordering::SeqCst);
    let dictation_partial = if is_dictating {
        ctrl.dictation_partial.read().expect("dp").clone()
    } else {
        String::new()
    };

    // `/skill` autocomplete suggestions when composer starts with `/`
    let composer_draft = composer.read(cx_app).value().to_string();
    let skill_matches: Vec<(String, String, String)> = if let Some(rest) =
        composer_draft.strip_prefix('/')
        && !rest.contains('\n')
        && !rest.contains(' ')
    {
        let q = rest.to_ascii_lowercase();
        ctrl.skills
            .list_skills()
            .into_iter()
            .filter(|s| {
                s.enabled
                    && (q.is_empty()
                        || s.id.to_ascii_lowercase().contains(&q)
                        || s.display_name.to_ascii_lowercase().contains(&q))
            })
            .take(5)
            .map(|s| (s.id, s.display_name, s.description))
            .collect()
    } else {
        Vec::new()
    };

    let pending_views: Vec<PendingAttachmentView> = ctrl
        .pending_attachments
        .read()
        .expect("att")
        .iter()
        .enumerate()
        .map(|(i, att)| PendingAttachmentView {
            index: i,
            label: att
                .file_name
                .clone()
                .unwrap_or_else(|| att.mime_type.clone()),
            image: ctrl.gpui_image_for_attachment(att),
        })
        .collect();
    let is_streaming = ctrl.is_streaming.load(Ordering::SeqCst);
    let pending_steer_count = ctrl.pending_steering_count.load(Ordering::SeqCst);
    let stream_elapsed = ctrl.stream_elapsed_secs();
    let (stream_text, stream_reasoning, stream_status) = if is_streaming {
        (
            ctrl.stream_text.read().expect("st").clone(),
            ctrl.stream_reasoning.read().expect("sr").clone(),
            ctrl.stream_status.read().expect("ss").clone(),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    let last_telemetry = ctrl.last_telemetry.read().expect("tel").clone();

    let action_req = ctrl.gates.action.current_pending();
    let root_req = ctrl.gates.root.current_pending();
    let mem_req = ctrl.gates.memory.current_pending();
    let plan_req = ctrl.gates.plan.current_pending();
    let soul_req = ctrl.gates.soul.current_pending();

    let ctrl_provider = ctrl.clone();
    let ctrl_theme = ctrl.clone();
    let ctrl_full_access = ctrl.clone();
    let ctrl_dry_run = ctrl.clone();
    let ctrl_attach = ctrl.clone();
    let ctrl_mic = ctrl.clone();
    let ctrl_send = ctrl.clone();
    let ctrl_steer = ctrl.clone();
    let ctrl_stop = ctrl.clone();
    let ctrl_dui = ctrl.clone();
    let comp_for_send = composer.clone();
    let comp_for_clear = composer.clone();
    let comp_for_steer = composer.clone();
    let comp_for_steer_clear = composer.clone();
    let line = hairline(palette);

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

    let rendered_messages: Vec<gpui_kit::AnyElement> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| show_tool_runs || m.role != ChatRole::Tool)
        .map(|(idx, msg)| {
            let extra_tel = if Some(idx) == last_assistant_idx {
                last_telemetry.as_ref()
            } else {
                None
            };
            render_message_bubble(
                ctrl,
                idx,
                msg,
                palette,
                expanded_reasoning.contains(&msg.id),
                show_thinking,
                show_tool_runs,
                show_stats,
                speaking_id.as_deref() == Some(msg.id.as_str()),
                extra_tel,
                editing_message,
                callbacks,
                &mut dui_ctx,
            )
        })
        .collect();

    let rendered_stream_markdown = if is_streaming && !stream_text.is_empty() {
        Some(
            render_markdown_with_ui(&stream_text, palette, "streaming", Some(&mut dui_ctx))
                .into_any_element(),
        )
    } else {
        None
    };

    let show_horizon = messages.is_empty() && !is_streaming;
    let horizon_el = if show_horizon {
        Some(render_horizon_home(ctrl, palette))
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
        // Quiet Header Bar (52px)
        .child(
            div()
                .w_full()
                .h(px(52.0))
                .flex_shrink_0()
                .px(px(20.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .border_b_1()
                .border_color(line)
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
                                .id("header-model-pill")
                                .cursor_pointer()
                                .max_w(px(360.0))
                                .min_w_0()
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(999.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .on_click(move |_, _, cx| {
                                    *ctrl_provider.active_settings_section.write().expect("sec") =
                                        SettingsSection::Services;
                                    *ctrl_provider.active_route.write().expect("r") =
                                        AppRoute::Settings;
                                    cx.refresh_windows();
                                })
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .flex_shrink_0()
                                        .rounded(px(999.0))
                                        .bg(argb_to_hsla(palette.primary)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(format!("{provider_name} · {model_name}")),
                                ),
                        )
                        .when(total_privacy, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(999.0))
                                    .bg(argb_alpha(palette.tertiary, 0.16))
                                    .border_1()
                                    .border_color(argb_alpha(palette.tertiary, 0.45))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.tertiary))
                                    .child("Total Privacy"),
                            )
                        })
                        .when(full_access, |el| {
                            el.child(
                                div()
                                    .id("header-full-access-pill")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(999.0))
                                    .bg(argb_to_hsla(palette.error_container))
                                    .border_1()
                                    .border_color(argb_alpha(palette.error, 0.55))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_error_container))
                                    .on_click(move |_, _, cx| {
                                        ctrl_full_access.disable_full_access();
                                        cx.refresh_windows();
                                    })
                                    .child("Full Access ×"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("header-dry-run-toggle")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(999.0))
                                .bg(if dry_run {
                                    argb_to_hsla(palette.primary_container)
                                } else {
                                    argb_to_hsla(palette.surface_container)
                                })
                                .border_1()
                                .border_color(if dry_run {
                                    argb_alpha(palette.primary, 0.5)
                                } else {
                                    line
                                })
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .text_size(px(11.5))
                                .font_weight(if dry_run {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if dry_run {
                                    argb_to_hsla(palette.on_primary_container)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                })
                                .on_click(move |_, _, cx| {
                                    ctrl_dry_run.toggle_dry_run();
                                    cx.refresh_windows();
                                })
                                .child(if dry_run { "Dry-Run: ON" } else { "Dry-Run" }),
                        )
                        .child(
                            div()
                                .id("header-theme-toggle")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(5.0))
                                .rounded(px(999.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .whitespace_nowrap()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, _, cx| {
                                    let all = ThemeMode::ALL;
                                    let cur = ctrl_theme.settings.theme_mode();
                                    let idx = all.iter().position(|&m| m == cur).unwrap_or(0);
                                    let next = all[(idx + 1) % all.len()];
                                    ctrl_theme.settings.set_theme_mode(next);
                                    let _ = ctrl_theme
                                        .ui_tx
                                        .send(crate::state::UiNotification::ThemeChanged);
                                    cx.refresh_windows();
                                })
                                .child(ctrl.settings.theme_mode().display_name()),
                        ),
                ),
        )
        // Global 5-Gate Approval Banner Area
        .when_some(action_req, |el, req| {
            let g_allow = ctrl.gates.action.clone();
            let g_deny = ctrl.gates.action.clone();
            let req_id = req.id;
            el.child(approval_banner(
                "gate-action",
                palette,
                &format!("Confirm action: {}", req.title),
                &req.target_name,
                move || {
                    g_allow.respond(req_id, true);
                },
                move || {
                    g_deny.respond(req_id, false);
                },
            ))
        })
        .when_some(root_req, |el, req| {
            let g_allow = ctrl.gates.root.clone();
            let g_deny = ctrl.gates.root.clone();
            let req_id = req.id;
            el.child(approval_banner(
                "gate-root",
                palette,
                "Administrator shell approval",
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
                "Memory update approval",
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
            el.child(approval_banner(
                "gate-plan",
                palette,
                &format!("Approve plan: {}", req.title),
                &req.steps.join(" -> "),
                move || {
                    g_allow.respond(
                        req_id,
                        gestu_tools::gates::PlanApprovalDecision::ApproveOnce,
                    );
                },
                move || {
                    g_deny.respond(req_id, gestu_tools::gates::PlanApprovalDecision::Cancel);
                },
            ))
        })
        .when_some(soul_req, |el, req| {
            let g_allow = ctrl.gates.soul.clone();
            let g_deny = ctrl.gates.soul.clone();
            let req_id = req.id;
            el.child(approval_banner(
                "gate-soul",
                palette,
                "Soul update approval",
                &req.addition,
                move || {
                    g_allow.respond(req_id, true);
                },
                move || {
                    g_deny.respond(req_id, false);
                },
            ))
        })
        // Scrollable Transcript / Horizon Home
        .child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .w_full()
                        .max_w(px(820.0))
                        .mx_auto()
                        .px(px(24.0))
                        .py(px(24.0))
                        .flex()
                        .flex_col()
                        .gap(px(20.0))
                        .when_some(horizon_el, |el, home| el.child(home))
                        .children(rendered_messages)
                        .when(is_streaming, |el| {
                            let status_label = if stream_status.is_empty() {
                                "Generating...".to_string()
                            } else {
                                stream_status.clone()
                            };
                            let elapsed_pill = stream_elapsed.map(|s| format!("{s:.1}s"));
                            el.child(
                                div()
                                    .w_full()
                                    .min_w_0()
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
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(palette.primary))
                                                    .child("Gestu"),
                                            )
                                            .child(
                                                div()
                                                    .px(px(8.0))
                                                    .py(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(argb_to_hsla(palette.surface_container))
                                                    .border_1()
                                                    .border_color(line)
                                                    .text_size(px(11.5))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(status_label),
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
                                                        .px(px(7.0))
                                                        .py(px(2.0))
                                                        .rounded(px(999.0))
                                                        .bg(argb_to_hsla(
                                                            palette.secondary_container,
                                                        ))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(argb_to_hsla(
                                                            palette.on_secondary_container,
                                                        ))
                                                        .child(format!(
                                                            "Steering queued ({pending_steer_count})"
                                                        )),
                                                )
                                            }),
                                    )
                                    .when(show_thinking && !stream_reasoning.is_empty(), |inner| {
                                        inner.child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .pl(px(12.0))
                                                .border_l_2()
                                                .border_color(argb_alpha(palette.primary, 0.45))
                                                .text_size(px(13.0))
                                                .line_height(px(20.0))
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .child(stream_reasoning.clone()),
                                        )
                                    })
                                    .when_some(rendered_stream_markdown, |inner, md_el| {
                                        inner.child(md_el)
                                    }),
                            )
                        }),
                ),
        )
        // Floating Pill Composer Dock + `/skill` Autocomplete + Dictation Strip
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(20.0))
                .pb(px(18.0))
                .pt(px(8.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                // `/skill` Autocomplete Popup
                .when(!skill_matches.is_empty(), |el| {
                    let mut popup = div()
                        .w_full()
                        .max_w(px(820.0))
                        .mx_auto()
                        .p(px(6.0))
                        .rounded(px(12.0))
                        .bg(argb_to_hsla(palette.surface_container_high))
                        .border_1()
                        .border_color(line)
                        .flex()
                        .flex_col()
                        .gap(px(2.0));
                    for (sid, sname, sdesc) in skill_matches {
                        let comp_pick = composer.clone();
                        let insert_text = format!("Use the `{sid}` skill: ");
                        popup = popup.child(
                            div()
                                .id(SharedString::from(format!("skill-ac-{sid}")))
                                .cursor_pointer()
                                .w_full()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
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
                // Live Dictation Partial Preview
                .when(is_dictating && !dictation_partial.is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .max_w(px(820.0))
                            .mx_auto()
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(10.0))
                            .bg(argb_alpha(palette.primary_container, 0.7))
                            .border_1()
                            .border_color(argb_alpha(palette.primary, 0.4))
                            .text_size(px(12.0))
                            .text_color(argb_to_hsla(palette.on_primary_container))
                            .child(format!("🎙 {dictation_partial}")),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .max_w(px(820.0))
                        .mx_auto()
                        .rounded(px(22.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .px(px(14.0))
                        .py(px(10.0))
                        .flex()
                        .flex_col()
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
                                if let Some(img_handle) = att.image {
                                    let preview_cb = callbacks.on_open_image_preview.clone();
                                    let preview_img = Arc::clone(&img_handle);
                                    let preview_lbl = att.label.clone();
                                    row = row.child(
                                        div()
                                            .relative()
                                            .w(px(58.0))
                                            .h(px(58.0))
                                            .rounded(px(10.0))
                                            .border_1()
                                            .border_color(line)
                                            .overflow_hidden()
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
                                                    .top(px(2.0))
                                                    .right(px(2.0))
                                                    .w(px(18.0))
                                                    .h(px(18.0))
                                                    .rounded(px(999.0))
                                                    .bg(argb_alpha(palette.background, 0.85))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(11.0))
                                                    .text_color(argb_to_hsla(palette.on_background))
                                                    .on_click(move |_, _, cx| {
                                                        c_rem.remove_pending_attachment(i);
                                                        cx.refresh_windows();
                                                    })
                                                    .child("×"),
                                            ),
                                    );
                                } else {
                                    row = row.child(
                                        div()
                                            .id(SharedString::from(format!("att-rem-{i}")))
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(8.0))
                                            .bg(argb_to_hsla(palette.surface_container_high))
                                            .border_1()
                                            .border_color(line)
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .on_click(move |_, _, cx| {
                                                c_rem.remove_pending_attachment(i);
                                                cx.refresh_windows();
                                            })
                                            .child(format!("{} ×", att.label)),
                                    );
                                }
                            }
                            el.child(row)
                        })
                        .child(
                            div().w_full().min_w_0().child(
                                Textarea::new(composer)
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
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .id("attach-file-btn")
                                                .cursor_pointer()
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(8.0))
                                                .hover(|s| {
                                                    s.bg(argb_to_hsla(
                                                        palette.surface_container_high,
                                                    ))
                                                })
                                                .text_size(px(12.5))
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .on_click(move |_, _, cx| {
                                                    if let Some(paths) =
                                                        rfd::FileDialog::new().pick_files()
                                                    {
                                                        for p in paths {
                                                            let _ = ctrl_attach
                                                                .add_attachment_from_path(&p);
                                                        }
                                                        cx.refresh_windows();
                                                    }
                                                })
                                                .child("+ Attach"),
                                        )
                                        .child(
                                            div()
                                                .id("mic-dictate-btn")
                                                .cursor_pointer()
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(8.0))
                                                .bg(if is_dictating {
                                                    argb_to_hsla(palette.error_container)
                                                } else {
                                                    argb_alpha(palette.surface_container_high, 0.0)
                                                })
                                                .hover(|s| {
                                                    s.bg(argb_to_hsla(
                                                        palette.surface_container_high,
                                                    ))
                                                })
                                                .text_size(px(12.0))
                                                .font_weight(if is_dictating {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if is_dictating {
                                                    argb_to_hsla(palette.on_error_container)
                                                } else {
                                                    argb_to_hsla(palette.on_surface_variant)
                                                })
                                                .on_click(move |_, _, cx| {
                                                    ctrl_mic.toggle_dictation();
                                                    cx.refresh_windows();
                                                })
                                                .child(if is_dictating {
                                                    "● Listening"
                                                } else {
                                                    "🎙 Mic"
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(argb_alpha(
                                                    palette.on_surface_variant,
                                                    0.75,
                                                ))
                                                .child(if is_streaming {
                                                    "Enter to steer mid-turn · Esc to stop"
                                                } else {
                                                    "Enter send · /skill · Ctrl+V image"
                                                }),
                                        ),
                                )
                                .when(!is_streaming, |el| {
                                    el.child(
                                        div()
                                            .id("send-msg-btn")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .px(px(16.0))
                                            .py(px(6.0))
                                            .rounded(px(999.0))
                                            .bg(argb_to_hsla(palette.primary))
                                            .hover(|s| s.bg(argb_alpha(palette.primary, 0.86)))
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_primary))
                                            .on_click(move |_, window, cx| {
                                                let text =
                                                    comp_for_send.read(cx).value().to_string();
                                                comp_for_clear.update(cx, |st, cx_in| {
                                                    st.set_value("", window, cx_in);
                                                });
                                                ctrl_send.send_user_message(text);
                                            })
                                            .child("Send"),
                                    )
                                })
                                .when(is_streaming, |el| {
                                    el.child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id("steer-msg-btn")
                                                    .cursor_pointer()
                                                    .flex_shrink_0()
                                                    .px(px(12.0))
                                                    .py(px(6.0))
                                                    .rounded(px(999.0))
                                                    .bg(argb_to_hsla(palette.secondary_container))
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(
                                                        palette.on_secondary_container,
                                                    ))
                                                    .on_click(move |_, window, cx| {
                                                        let text = comp_for_steer
                                                            .read(cx)
                                                            .value()
                                                            .to_string();
                                                        if !text.trim().is_empty() {
                                                            comp_for_steer_clear.update(
                                                                cx,
                                                                |st, cx_in| {
                                                                    st.set_value("", window, cx_in);
                                                                },
                                                            );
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
                                                    .px(px(16.0))
                                                    .py(px(6.0))
                                                    .rounded(px(999.0))
                                                    .bg(argb_to_hsla(palette.error_container))
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(
                                                        palette.on_error_container,
                                                    ))
                                                    .on_click(move |_, _, _| {
                                                        ctrl_stop.stop_streaming();
                                                    })
                                                    .child("Stop"),
                                            ),
                                    )
                                }),
                        ),
                ),
        )
}

fn horizon_greeting_for_hour(hour: u32) -> (&'static str, &'static str) {
    match hour {
        5..=11 => ("Good morning", "A quiet start — what are we working on today?"),
        12..=16 => ("Good afternoon", "Pick up where you left off or start something new."),
        17..=21 => ("Good evening", "Winding down or diving deep — Gestu is ready."),
        _ => ("Good night", "Private local and cloud workspace, always on your terms."),
    }
}

fn render_horizon_home(ctrl: &Arc<AppController>, palette: &GestuPalette) -> impl IntoElement {
    let hour = chrono::Local::now().hour();
    let (greeting, tagline) = horizon_greeting_for_hour(hour);
    let line = hairline(palette);
    let cur_id = ctrl.current_conversation_id.read().expect("cid").clone();
    let recent: Vec<(String, String, usize)> = ctrl
        .saved_conversations
        .read()
        .expect("convs")
        .iter()
        .filter(|c| c.id != cur_id && !c.messages.is_empty())
        .take(3)
        .map(|c| {
            let t = if c.title.trim().is_empty() {
                "Untitled chat".to_string()
            } else {
                c.title.clone()
            };
            (c.id.clone(), t, c.messages.len())
        })
        .collect();

    let c1 = ctrl.clone();
    let c2 = ctrl.clone();
    let c3 = ctrl.clone();
    let c4 = ctrl.clone();

    div()
        .w_full()
        .pt(px(40.0))
        .pb(px(16.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(20.0))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .font_family("Cinzel")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(argb_to_hsla(palette.primary))
                        .child("GESTU HORIZON"),
                )
                .child(
                    div()
                        .text_size(px(28.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(greeting),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(tagline),
                ),
        )
        .child(
            div()
                .w(px(220.0))
                .h(px(2.0))
                .rounded(px(999.0))
                .bg(argb_alpha(palette.primary, 0.45)),
        )
        .child(
            div()
                .w_full()
                .max_w(px(680.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .gap(px(10.0))
                        .child(horizon_prompt_card(
                            "horizon-briefing",
                            "Daily Briefing",
                            "Review open tasks, reminders, and priorities",
                            palette,
                            move || {
                                c1.send_user_message(
                                    "Give me a concise briefing of my open tasks and commitments"
                                        .into(),
                                )
                            },
                        ))
                        .child(horizon_prompt_card(
                            "horizon-workspace",
                            "Inspect Workspace",
                            "Explore and summarize files in your workspace folder",
                            palette,
                            move || {
                                c2.send_user_message(
                                    "List and summarize the files in my workspace folder".into(),
                                )
                            },
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .gap(px(10.0))
                        .child(horizon_prompt_card(
                            "horizon-code",
                            "Debug & Architect",
                            "Analyze code, trace bugs, or design a clean solution",
                            palette,
                            move || {
                                c3.send_user_message(
                                    "Help me review an architecture trade-off and suggest improvements"
                                        .into(),
                                )
                            },
                        ))
                        .child(horizon_prompt_card(
                            "horizon-card",
                            "Interactive Card",
                            "Build a live interactive checklist or decision card",
                            palette,
                            move || {
                                c4.send_user_message(
                                    "Create a clean interactive gestu-ui card to plan my top 3 priorities today"
                                        .into(),
                                )
                            },
                        )),
                ),
        )
        .when(!recent.is_empty(), |el| {
            let mut bar = div()
                .w_full()
                .max_w(px(680.0))
                .pt(px(8.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Recent chats"),
                );
            let mut pills = div().w_full().flex().flex_row().flex_wrap().gap(px(8.0));
            for (cid, title, count) in recent {
                let c_jump = ctrl.clone();
                let cid_click = cid.clone();
                pills = pills.child(
                    div()
                        .id(SharedString::from(format!("horizon-recent-{cid}")))
                        .cursor_pointer()
                        .max_w(px(215.0))
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(10.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .on_click(move |_, _, cx| {
                            c_jump.select_conversation(&cid_click);
                            cx.refresh_windows();
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!("{count}")),
                        ),
                );
            }
            bar = bar.child(pills);
            el.child(bar)
        })
}

fn horizon_prompt_card(
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    palette: &GestuPalette,
    on_click: impl Fn() + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .p(px(14.0))
        .rounded(px(14.0))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .on_click(move |_, _, cx| {
            on_click();
            cx.refresh_windows();
        })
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
                .line_height(px(17.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(subtitle),
        )
}

fn approval_banner(
    id_prefix: &'static str,
    palette: &GestuPalette,
    title: &str,
    detail: &str,
    on_allow: impl Fn() + 'static,
    on_deny: impl Fn() + 'static,
) -> impl IntoElement {
    div()
        .w_full()
        .max_w(px(820.0))
        .mx_auto()
        .px(px(24.0))
        .pt(px(12.0))
        .child(
            div()
                .w_full()
                .p(px(14.0))
                .rounded(px(12.0))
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
                                .rounded(px(8.0))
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
                                .rounded(px(8.0))
                                .bg(argb_to_hsla(palette.error_container))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_error_container))
                                .on_click(move |_, _, cx| {
                                    on_deny();
                                    cx.refresh_windows();
                                })
                                .child("Deny"),
                        ),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_message_bubble(
    ctrl: &Arc<AppController>,
    msg_index: usize,
    msg: &ChatMessage,
    palette: &GestuPalette,
    reasoning_expanded: bool,
    show_thinking: bool,
    show_tool_runs: bool,
    show_stats: bool,
    is_speaking: bool,
    extra_telemetry: Option<&crate::state::TelemetrySnapshot>,
    editing_message: Option<&(usize, Entity<InputState>)>,
    callbacks: &ChatCallbacks,
    dui_ctx: &mut DynamicUiContext<'_>,
) -> gpui_kit::AnyElement {
    let is_user = msg.role == ChatRole::User;
    let is_tool = msg.role == ChatRole::Tool;
    let line = hairline(palette);

    if is_tool {
        let (_, tool_name, content, dur) =
            msg.tool_result().unwrap_or((&None, &None, "", None));
        let label = format!(
            "{} · {} ms",
            tool_name.as_deref().unwrap_or("tool"),
            dur.unwrap_or(0)
        );
        return div()
            .w_full()
            .min_w_0()
            .px(px(14.0))
            .py(px(10.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(line)
            .bg(argb_to_hsla(palette.surface_container_low))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_family("JetBrains Mono")
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(argb_to_hsla(palette.primary))
                    .child(label),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.0))
                    .font_family("JetBrains Mono")
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(content.chars().take(600).collect::<String>()),
            )
            .into_any_element();
    }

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
                        .p(px(12.0))
                        .rounded(px(16.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(argb_to_hsla(palette.primary))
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
                                        .rounded(px(8.0))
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
                                        .rounded(px(8.0))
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

        let att_thumbs: Vec<(String, Option<Arc<gpui_kit::Image>>)> = msg
            .attachments
            .iter()
            .map(|a| {
                (
                    a.file_name
                        .clone()
                        .unwrap_or_else(|| a.mime_type.clone()),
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
        let ctrl_branch = ctrl.clone();

        return div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(4.0))
            .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                on_ctx(
                    ev.position,
                    msg_index,
                    ctx_id.clone(),
                    ChatRole::User,
                    ctx_text.clone(),
                    false,
                    cx,
                );
            })
            .when(!att_thumbs.is_empty(), |el| {
                let mut row = div().flex().flex_row().flex_wrap().justify_end().gap(px(6.0));
                for (a_idx, (lbl, maybe_img)) in att_thumbs.into_iter().enumerate() {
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
                                .rounded(px(12.0))
                                .border_1()
                                .border_color(line)
                                .overflow_hidden()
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
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(8.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(lbl),
                        );
                    }
                }
                el.child(row)
            })
            .child(
                div()
                    .max_w(px(580.0))
                    .min_w_0()
                    .px(px(16.0))
                    .py(px(11.0))
                    .rounded(px(20.0))
                    .rounded_br(px(6.0))
                    .bg(argb_to_hsla(palette.primary_container))
                    .text_size(px(14.5))
                    .line_height(px(22.0))
                    .text_color(argb_to_hsla(palette.on_primary_container))
                    .child(msg_text),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(msg_action_btn(
                        SharedString::from(format!("act-copy-{msg_id}")),
                        "Copy",
                        palette,
                        move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        },
                    ))
                    .child(msg_action_btn(
                        SharedString::from(format!("act-edit-{msg_id}")),
                        "Edit",
                        palette,
                        move |window, cx| {
                            on_edit(msg_index, edit_text.clone(), window, cx);
                        },
                    ))
                    .child(msg_action_btn(
                        SharedString::from(format!("act-branch-{msg_id}")),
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
    let is_error = msg.status_note || msg_text.starts_with("Error:");
    let version_info = ctrl.message_version_info(msg_index);
    let telemetry_chips = if show_stats {
        format_telemetry_chips(msg, extra_telemetry)
    } else {
        Vec::new()
    };

    let md_el = render_markdown_with_ui(&msg_text, palette, &msg.id, Some(dui_ctx));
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

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
            on_ctx(
                ev.position,
                msg_index,
                ctx_id.clone(),
                ChatRole::Assistant,
                ctx_text.clone(),
                is_error,
                cx,
            );
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(if is_error {
                            palette.error
                        } else {
                            palette.primary
                        }))
                        .child(if is_error { "Gestu · Error" } else { "Gestu" }),
                )
                .when_some(msg.fallback_service_name.clone(), |el, fb| {
                    el.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(format!("Fallback: {fb}")),
                    )
                }),
        )
        .when_some(reasoning_text, |el, r| {
            let toggle_id = SharedString::from(format!("reas-{}", msg.id));
            let mid = msg_id.clone();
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
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(8.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, _, cx| {
                                    on_toggle_reas(mid.clone());
                                    cx.refresh_windows();
                                })
                                .child(if reasoning_expanded {
                                    "Hide reasoning ▴"
                                } else {
                                    "Show reasoning ▾"
                                }),
                        ),
                    )
                    .when(reasoning_expanded, |inner| {
                        inner.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .pl(px(12.0))
                                .py(px(4.0))
                                .border_l_2()
                                .border_color(argb_alpha(palette.primary, 0.45))
                                .text_size(px(13.0))
                                .line_height(px(20.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(r),
                        )
                    }),
            )
        })
        .child(md_el)
        // Created Files Cards
        .when(!msg.created_files.is_empty(), |el| {
            let mut row = div().w_full().flex().flex_row().flex_wrap().gap(px(8.0));
            for (fi, cf) in msg.created_files.iter().enumerate() {
                row = row.child(render_created_file_card(
                    &format!("{msg_id}-cf-{fi}"),
                    cf,
                    palette,
                ));
            }
            el.child(row)
        })
        .when(show_tool_runs && !msg.tool_calls().is_empty(), |el| {
            let names: Vec<String> = msg
                .tool_calls()
                .into_iter()
                .filter_map(|p| {
                    if let MessagePart::ToolCall { name, .. } = p {
                        Some(name.clone())
                    } else {
                        None
                    }
                })
                .collect();
            el.child(
                div()
                    .text_size(px(11.5))
                    .font_family("JetBrains Mono")
                    .text_color(argb_to_hsla(palette.tertiary))
                    .child(format!("Tools used: {}", names.join(", "))),
            )
        })
        // Assistant Footer: Actions + Speak/Stop + Version Switcher + Telemetry Chips
        .child(
            div()
                .w_full()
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
                        .gap(px(4.0))
                        .child(msg_action_btn(
                            SharedString::from(format!("act-copy-{msg_id}")),
                            "Copy",
                            palette,
                            move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    copy_text.clone(),
                                ));
                            },
                        ))
                        .when(!is_error, |el| {
                            el.child(msg_action_btn(
                                SharedString::from(format!("act-speak-{msg_id}")),
                                if is_speaking { "Stop TTS" } else { "Speak" },
                                palette,
                                move |_, cx| {
                                    if is_speaking {
                                        ctrl_speak.stop_speaking();
                                    } else {
                                        ctrl_speak
                                            .speak_message(speak_id.clone(), speak_text.clone());
                                    }
                                    cx.refresh_windows();
                                },
                            ))
                        })
                        .when(!is_error, |el| {
                            el.child(msg_action_btn(
                                SharedString::from(format!("act-regen-{msg_id}")),
                                "Regenerate",
                                palette,
                                move |_, cx| {
                                    ctrl_regen.regenerate_assistant_message(msg_index);
                                    cx.refresh_windows();
                                },
                            ))
                        })
                        .when(is_error, |el| {
                            el.child(msg_action_btn(
                                SharedString::from(format!("act-retry-{msg_id}")),
                                "Retry",
                                palette,
                                move |_, cx| {
                                    ctrl_retry.retry_failed_message(msg_index);
                                    cx.refresh_windows();
                                },
                            ))
                        })
                        .child(msg_action_btn(
                            SharedString::from(format!("act-branch-{msg_id}")),
                            "Branch",
                            palette,
                            move |_, cx| {
                                ctrl_branch.branch_conversation_from(msg_index);
                                cx.refresh_windows();
                            },
                        ))
                        .when_some(version_info, |el, (active, total)| {
                            el.child(
                                div()
                                    .ml(px(4.0))
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(7.0))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .border_1()
                                    .border_color(line)
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("ver-prev-{msg_id}")))
                                            .cursor_pointer()
                                            .px(px(4.0))
                                            .text_size(px(11.5))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .hover(|s| s.text_color(argb_to_hsla(palette.primary)))
                                            .on_click(move |_, _, cx| {
                                                ctrl_vprev.switch_message_version(msg_index, -1);
                                                cx.refresh_windows();
                                            })
                                            .child("‹"),
                                    )
                                    .child(
                                        div()
                                            .font_family("JetBrains Mono")
                                            .text_size(px(11.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(format!("{active}/{total}")),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("ver-next-{msg_id}")))
                                            .cursor_pointer()
                                            .px(px(4.0))
                                            .text_size(px(11.5))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .hover(|s| s.text_color(argb_to_hsla(palette.primary)))
                                            .on_click(move |_, _, cx| {
                                                ctrl_vnext.switch_message_version(msg_index, 1);
                                                cx.refresh_windows();
                                            })
                                            .child("›"),
                                    ),
                            )
                        }),
                )
                .when(!telemetry_chips.is_empty(), |el| {
                    let mut strip = div().flex().flex_row().flex_wrap().gap(px(4.0));
                    for chip in telemetry_chips {
                        strip = strip.child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .font_family("JetBrains Mono")
                                .text_size(px(10.5))
                                .text_color(argb_alpha(palette.on_surface_variant, 0.85))
                                .child(chip),
                        );
                    }
                    el.child(strip)
                }),
        )
        .into_any_element()
}

fn format_telemetry_chips(
    msg: &ChatMessage,
    extra_tel: Option<&crate::state::TelemetrySnapshot>,
) -> Vec<String> {
    let mut chips = Vec::new();
    if let Some(s) = &msg.stat {
        chips.push(format!("In {}", s.input_tokens));
        chips.push(format!("Out {}", s.output_tokens));
        let secs = (s.duration_ms.max(0) as f64) / 1000.0;
        chips.push(format!("{secs:.1}s"));
        if s.duration_ms > 0 && s.output_tokens > 0 {
            let tps = (s.output_tokens as f64) / (s.duration_ms as f64 / 1000.0);
            chips.push(format!("{tps:.1} tok/s"));
        }
        let cache_hit = extra_tel.map(|t| t.cache_hit_tokens).unwrap_or(0);
        if cache_hit > 0 && s.input_tokens > 0 {
            let pct = ((cache_hit as f64 / s.input_tokens as f64) * 100.0).round() as i64;
            chips.push(format!("cache {pct}%"));
        }
        let cost = extra_tel
            .and_then(|t| t.estimated_cost_usd)
            .or_else(|| {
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
            chips.push(format_cost_usd(usd));
        }
    } else if let Some(t) = extra_tel {
        chips.push(format!("In {}", t.input_tokens));
        chips.push(format!("Out {}", t.output_tokens));
        chips.push(format!("{:.1}s", t.elapsed_ms.max(0) as f64 / 1000.0));
        if t.tok_per_sec > 0.0 {
            chips.push(format!("{:.1} tok/s", t.tok_per_sec));
        }
        if t.cache_hit_tokens > 0 && t.input_tokens > 0 {
            let pct = ((t.cache_hit_tokens as f64 / t.input_tokens as f64) * 100.0).round() as i64;
            chips.push(format!("cache {pct}%"));
        }
        if let Some(usd) = t.estimated_cost_usd
            && usd > 0.0
        {
            chips.push(format_cost_usd(usd));
        }
    }
    chips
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
) -> impl IntoElement {
    let line = hairline(palette);
    let file_name = Path::new(&cf.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&cf.path)
        .to_string();
    let path_open = cf.path.clone();
    let path_reveal = cf.path.clone();

    div()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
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
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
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
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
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

fn open_path_default(path: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("explorer.exe")
            .arg(path)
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

fn reveal_in_explorer(path: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("explorer.exe")
            .arg(format!("/select,{path}"))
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

fn msg_action_btn(
    id: SharedString,
    label: &'static str,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(7.0))
        .py(px(3.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.07)))
        .text_size(px(11.5))
        .text_color(argb_alpha(palette.on_surface_variant, 0.85))
        .on_click(move |_, window, cx| {
            on_click(window, cx);
        })
        .child(label)
}
