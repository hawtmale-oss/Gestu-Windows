use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use chrono::Timelike as _;
use gestu_llm::pricing::{estimate_cost_usd, format_cost_usd};
use gestu_storage::models::{ChatMessage, ChatRole, CreatedFile, MessagePart, ThemeMode};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    ClipboardItem, Entity, FontWeight, ImageSource, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, Pixels, Point, SharedString, StatefulInteractiveElement, Styled,
    StyledImage as _, Window, div, img, prelude::FluentBuilder as _, px,
};

use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::dynamic_ui::DynamicUiContext;
use crate::ui::markdown::render_markdown_with_ui;

pub type StartEditFn = Arc<dyn Fn(usize, String, &mut Window, &mut gpui_kit::App) + 'static>;
pub type OpenImagePreviewFn =
    Arc<dyn Fn(String, Arc<gpui_kit::Image>, &mut gpui_kit::App) + 'static>;
pub type OpenChatContextMenuFn =
    Arc<dyn Fn(Point<Pixels>, usize, String, ChatRole, String, bool, &mut gpui_kit::App) + 'static>;

/// The expanded-reasoning key for the reply that is still streaming.
const LIVE_REASONING_KEY: &str = "__live_reasoning__";

pub struct ChatCallbacks {
    pub on_toggle_reasoning: Arc<dyn Fn(String) + 'static>,
    pub on_start_edit: StartEditFn,
    pub on_commit_edit: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_cancel_edit: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_open_image_preview: OpenImagePreviewFn,
    pub on_open_context_menu: OpenChatContextMenuFn,
    /// The transcript's scroll position, kept across frames so the view can follow a reply.
    pub transcript_scroll: gpui_kit::ScrollHandle,
    /// `(conversation id, message count)` at the last frame, to jump down on send or switch.
    pub scroll_memo: std::rc::Rc<std::cell::RefCell<(String, usize, bool)>>,
    /// Whether the transcript follows the newest text (the follow-lock).
    pub follow_lock: std::rc::Rc<std::cell::Cell<bool>>,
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
    let messages = Arc::clone(&*ctrl.chat_messages.read().expect("msgs"));
    let total_privacy = ctrl.settings.total_privacy_mode();
    let full_access = ctrl.settings.is_full_access_mode();
    let dry_run = ctrl.settings.dry_run_mode();
    let show_thinking = ctrl.settings.show_thinking_in_chat();
    let live_reasoning_open = expanded_reasoning.contains(LIVE_REASONING_KEY);
    let show_tool_runs = ctrl.settings.show_tool_runs_in_chat();
    let show_stats = ctrl.settings.show_response_stats_in_chat();
    let speaking_id = ctrl.is_speaking_msg_id.read().expect("spk").clone();
    let is_dictating = ctrl.is_dictating.load(Ordering::SeqCst);
    let voice_on = ctrl.voice_mode();
    let voice_phase = ctrl.voice_phase();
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
    let pending_attachment_count = pending_views.len();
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

    // The composer and its keyboard hint, as one block placed either under the transcript or,
    // on Home, on the Horizon waterline.
    // Follow-lock (Android's follow-reply lock). Locked, the view stays on the newest text while
    // an answer streams; scrolling up to read opens the lock; "Jump to latest" or the lock button
    // brings the reader back down and locks again. Sending a message or switching chats always
    // lands at the bottom.
    let transcript_scroll = callbacks.transcript_scroll.clone();
    let follow_lock = callbacks.follow_lock.clone();
    let near_bottom = {
        let off = transcript_scroll.offset();
        let max = transcript_scroll.max_offset();
        max.y <= px(1.0) || (-off.y) >= max.y - px(48.0)
    };
    {
        let conv_id = ctrl.current_conversation_id.read().expect("cid").clone();
        let mut memo = callbacks.scroll_memo.borrow_mut();
        let switched = memo.0 != conv_id;
        let grew = messages.len() > memo.1;
        let user_sent = grew && messages.last().is_some_and(|m| m.role == ChatRole::User);
        if switched || user_sent {
            follow_lock.set(true);
            transcript_scroll.scroll_to_bottom();
        } else if follow_lock.get() {
            // While locked the view is kept at the bottom every frame, so any distance from it
            // now is the reader scrolling up: that opens the lock.
            if !near_bottom && memo.2 {
                follow_lock.set(false);
            } else if is_streaming || grew {
                transcript_scroll.scroll_to_bottom();
            }
        }
        *memo = (conv_id, messages.len(), near_bottom);
    }
    let locked = follow_lock.get();
    let show_jump = !near_bottom && !messages.is_empty();
    let show_lock = !messages.is_empty();
    let jump_scroll = transcript_scroll.clone();
    let jump_lock = follow_lock.clone();
    let lock_scroll = transcript_scroll.clone();
    let lock_toggle = follow_lock.clone();

    let composer_block = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        // Floating over the bottom of the transcript: "Jump to latest" while scrolled up, and the
        // follow-lock at the right.
        .when(show_jump || show_lock, |el| {
            el.child(
                div()
                    .relative()
                    .w_full()
                    .h(px(0.0))
                    .when(show_jump, |row| {
                        row.child(
                            div()
                                .absolute()
                                .bottom(px(8.0))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(
                                    div()
                                        .id("jump-to-latest")
                                        .cursor_pointer()
                                        .h(px(30.0))
                                        .px(px(12.0))
                                        .rounded(px(999.0))
                                        .border_1()
                                        .border_color(argb_to_hsla(palette.outline_variant))
                                        .bg(argb_to_hsla(palette.surface_container_high))
                                        .shadow_md()
                                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_highest)))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .on_click(move |_, _, cx| {
                                            jump_lock.set(true);
                                            jump_scroll.scroll_to_bottom();
                                            cx.refresh_windows();
                                        })
                                        .child(crate::icons::icon(
                                            IconName::ArrowDown,
                                            px(14.0),
                                            argb_to_hsla(palette.primary),
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(if is_streaming {
                                                    "Follow the reply"
                                                } else {
                                                    "Jump to latest"
                                                }),
                                        ),
                                ),
                        )
                    })
                    .when(show_lock, |row| {
                        row.child(
                            div()
                                .absolute()
                                .bottom(px(8.0))
                                .right(px(28.0))
                                .child(
                                    div()
                                        .id("follow-lock")
                                        .cursor_pointer()
                                        .w(px(32.0))
                                        .h(px(32.0))
                                        .rounded(px(999.0))
                                        .border_1()
                                        .border_color(if locked {
                                            argb_alpha(palette.primary, 0.55)
                                        } else {
                                            argb_to_hsla(palette.outline_variant)
                                        })
                                        .bg(argb_to_hsla(palette.surface_container_high))
                                        .shadow_md()
                                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_highest)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_click(move |_, _, cx| {
                                            let next = !lock_toggle.get();
                                            lock_toggle.set(next);
                                            if next {
                                                lock_scroll.scroll_to_bottom();
                                            }
                                            cx.refresh_windows();
                                        })
                                        .child(crate::icons::icon(
                                            if locked { IconName::Lock } else { IconName::LockOpen },
                                            px(15.0),
                                            if locked {
                                                argb_to_hsla(palette.primary)
                                            } else {
                                                argb_to_hsla(palette.on_surface_variant)
                                            },
                                        )),
                                ),
                        )
                    }),
            )
        })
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
                    // Voice conversation strip: where the conversation is, what was heard, End.
                    .when(voice_on, |el| {
                        let c_end = ctrl.clone();
                        let (phase_label, phase_icon) = match voice_phase {
                            crate::voice::VoicePhase::Listening => ("Listening", IconName::Mic),
                            crate::voice::VoicePhase::Thinking => ("Thinking", IconName::Brain),
                            crate::voice::VoicePhase::Speaking => ("Speaking", IconName::Volume2),
                            crate::voice::VoicePhase::Off => ("", IconName::Mic),
                        };
                        let heard = if is_dictating && dictation_partial != "Listening..." {
                            dictation_partial.clone()
                        } else {
                            String::new()
                        };
                        el.child(
                            div()
                                .w_full()
                                .max_w(px(820.0))
                                .mx_auto()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(12.0))
                                .bg(argb_alpha(palette.primary, 0.10))
                                .border_1()
                                .border_color(argb_alpha(palette.primary, 0.4))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .child(crate::icons::icon(phase_icon, px(16.0), argb_to_hsla(palette.primary)))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.primary))
                                        .child(format!("Voice conversation · {phase_label}")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .italic()
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(heard),
                                )
                                .child(
                                    div()
                                        .id("voice-end-btn")
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(999.0))
                                        .bg(argb_to_hsla(palette.error_container))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_error_container))
                                        .on_click(move |_, _, cx| {
                                            c_end.toggle_voice_mode();
                                            cx.refresh_windows();
                                        })
                                        .child("End"),
                                ),
                        )
                    })
                    // Live Dictation Partial Preview
                    .when(!voice_on && is_dictating && !dictation_partial.is_empty(), |el| {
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
                            .child({
                                // Toolbar: attach + mic on the left, then the model and thinking chips
                                // and the local engine readout; send/stop on the right.
                                let mut left = div()
                                    .flex_1()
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
                                    .child(crate::ui::composer::icon_button(
                                        "mic-dictate-btn",
                                        if is_dictating { IconName::AudioLines } else { IconName::Mic },
                                        palette,
                                        is_dictating,
                                        move |_, cx| {
                                            ctrl_mic.toggle_dictation();
                                            cx.refresh_windows();
                                        },
                                    ))
                                    .child({
                                        let c_voice = ctrl.clone();
                                        crate::ui::composer::icon_button(
                                            "voice-mode-btn",
                                            IconName::AudioLines,
                                            palette,
                                            voice_on,
                                            move |_, cx| {
                                                c_voice.toggle_voice_mode();
                                                cx.refresh_windows();
                                            },
                                        )
                                    })
                                    .child(div().w(px(4.0)))
                                    .child(crate::ui::composer::model_chip(ctrl, palette));
                                if let Some(th) = crate::ui::composer::thinking_chip(ctrl, palette) {
                                    left = left.child(th);
                                }
                                if let Some(pill) = crate::ui::composer::local_engine_pill(ctrl, palette) {
                                    left = left.child(pill);
                                }
                                let has_draft = !composer_draft.trim().is_empty()
                                    || pending_attachment_count > 0;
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
                                                .h(px(32.0))
                                                .px(px(12.0))
                                                .rounded(px(999.0))
                                                .flex()
                                                .items_center()
                                                .bg(argb_to_hsla(palette.secondary_container))
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_secondary_container))
                                                .on_click(move |_, window, cx| {
                                                    let text = comp_for_steer.read(cx).value().to_string();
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
                                                .w(px(34.0))
                                                .h(px(34.0))
                                                .rounded(px(999.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .bg(argb_to_hsla(palette.error_container))
                                                .hover(|s| s.bg(argb_alpha(palette.error, 0.35)))
                                                .on_click(move |_, _, _| {
                                                    ctrl_stop.stop_streaming();
                                                })
                                                .child(crate::icons::icon(
                                                    IconName::Square,
                                                    px(14.0),
                                                    argb_to_hsla(palette.on_error_container),
                                                )),
                                        )
                                    })
                                    .when(!is_streaming, |el| {
                                        el.child(
                                            div()
                                                .id("send-msg-btn")
                                                .flex_shrink_0()
                                                .w(px(34.0))
                                                .h(px(34.0))
                                                .rounded(px(999.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .bg(if has_draft {
                                                    argb_to_hsla(palette.primary)
                                                } else {
                                                    argb_alpha(palette.on_surface_variant, 0.18)
                                                })
                                                .when(has_draft, |b| {
                                                    b.cursor_pointer()
                                                        .hover(|s| s.bg(argb_alpha(palette.primary, 0.86)))
                                                })
                                                .on_click(move |_, window, cx| {
                                                    let text = comp_for_send.read(cx).value().to_string();
                                                    comp_for_clear.update(cx, |st, cx_in| {
                                                        st.set_value("", window, cx_in);
                                                    });
                                                    ctrl_send.send_user_message(text);
                                                })
                                                .child(crate::icons::icon(
                                                    IconName::ArrowUp,
                                                    px(17.0),
                                                    if has_draft {
                                                        argb_to_hsla(palette.on_primary)
                                                    } else {
                                                        argb_alpha(palette.on_surface_variant, 0.7)
                                                    },
                                                )),
                                        )
                                    })
                            }),
                    ),
        )
        .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .pb(px(8.0))
                    .mt(px(-12.0))
                    .flex()
                    .justify_center()
                    .text_size(px(10.5))
                    .text_color(argb_alpha(palette.on_surface_variant, 0.6))
                    .child(if is_streaming {
                        "Enter steers the reply · Esc stops"
                    } else {
                        "Enter to send · Shift+Enter new line · / for skills · Ctrl+V pastes images"
                    }),
        );

    let show_horizon = messages.is_empty() && !is_streaming;
    let (home_el, bottom_dock) = if show_horizon {
        (
            Some(render_horizon_home(ctrl, palette, composer_block, window).into_any_element()),
            None,
        )
    } else {
        crate::ui::horizon::home_hidden();
        (None, Some(composer_block))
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
                        .child(crate::ui::composer::header_model_pill(ctrl, palette))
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
        .when_some(home_el, |el, home| el.child(home))
        // Scrollable Transcript / Horizon Home
        .when(!show_horizon, |el| el.child(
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
                        .max_w(px(820.0))
                        .mx_auto()
                        .px(px(24.0))
                        .py(px(24.0))
                        .flex()
                        .flex_col()
                        .gap(px(20.0))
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
                                        // The live trace sits folded in a pill with its latest
                                        // line; a click opens the whole trace, another folds it.
                                        let open = live_reasoning_open;
                                        let toggle = callbacks.on_toggle_reasoning.clone();
                                        let words = stream_reasoning.split_whitespace().count();
                                        let latest: String = {
                                            let last = stream_reasoning
                                                .trim_end()
                                                .rsplit('\n')
                                                .find(|l| !l.trim().is_empty())
                                                .unwrap_or("")
                                                .trim();
                                            let chars: Vec<char> = last.chars().collect();
                                            if chars.len() > 140 {
                                                format!("…{}", chars[chars.len() - 140..].iter().collect::<String>())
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
                                                        .px(px(10.0))
                                                        .py(px(6.0))
                                                        .rounded(px(10.0))
                                                        .bg(argb_alpha(palette.primary, 0.07))
                                                        .hover(|s| s.bg(argb_alpha(palette.primary, 0.12)))
                                                        .flex()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .on_click(move |_, _, cx| {
                                                            toggle(LIVE_REASONING_KEY.to_string());
                                                            cx.refresh_windows();
                                                        })
                                                        .child(crate::icons::icon(
                                                            IconName::Brain,
                                                            px(14.0),
                                                            argb_to_hsla(palette.primary),
                                                        ))
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .text_size(px(12.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(argb_to_hsla(palette.primary))
                                                                .child(format!("Thinking · {words} words")),
                                                        )
                                                        .when(!open, |row| {
                                                            row.child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .text_size(px(12.0))
                                                                    .italic()
                                                                    .text_color(argb_alpha(palette.on_surface_variant, 0.8))
                                                                    .child(latest),
                                                            )
                                                        })
                                                        .when(open, |row| row.child(div().flex_1()))
                                                        .child(crate::icons::icon(
                                                            if open { IconName::ChevronUp } else { IconName::ChevronDown },
                                                            px(13.0),
                                                            argb_to_hsla(palette.on_surface_variant),
                                                        )),
                                                )
                                                .when(open, |col| {
                                                    col.child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .pl(px(12.0))
                                                            .border_l_2()
                                                            .border_color(argb_alpha(palette.primary, 0.45))
                                                            .text_size(px(13.0))
                                                            .line_height(px(20.0))
                                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                                            .child(stream_reasoning.clone()),
                                                    )
                                                }),
                                        )
                                    })
                                    .when_some(rendered_stream_markdown, |inner, md_el| {
                                        inner.child(md_el)
                                    }),
                            )
                        }),
                ),
        ))
        // Composer docked under the transcript (on Home it sits on the waterline instead)
        .when_some(bottom_dock, |el, dock| el.child(dock))
}

/// The greeting's two lines for the hour (Android `PartOfDay`).
fn horizon_greeting_for_hour(hour: u32) -> (&'static str, &'static str) {
    match hour {
        5..=11 => ("Good morning.", "A clear sky. Where shall we start?"),
        12..=16 => ("Good afternoon.", "The day is in full light. What's next?"),
        17..=21 => ("Good evening.", "The day is settling. What's next?"),
        _ => ("Still up?", "Quiet hours. What's on your mind?"),
    }
}

/// Home, in the Horizon design: the greeting, the Horizon scene, the composer on the waterline
/// under it, four shortcuts, and the Recent chats bar along the bottom. Nothing else.
fn render_horizon_home(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    composer_block: gpui_kit::Div,
    window: &mut Window,
) -> impl IntoElement {
    let hour = chrono::Local::now().hour();
    let (greeting, line) = horizon_greeting_for_hour(hour);
    let frame = crate::ui::horizon::scene_frame(palette);
    if frame.animating {
        window.request_animation_frame();
    }
    let scene = frame.image;
    // Every entrance frame drawn invisibly, so each is decoded before its turn.
    let preload = frame.preload;
    let cur_id = ctrl.current_conversation_id.read().expect("cid").clone();
    let recent: Vec<(String, String)> = ctrl
        .saved_conversations
        .read()
        .expect("convs")
        .iter()
        .filter(|c| c.id != cur_id && !c.messages.is_empty())
        .take(4)
        .map(|c| {
            let t = if c.title.trim().is_empty() {
                "Untitled chat".to_string()
            } else {
                c.title.clone()
            };
            (c.id.clone(), t)
        })
        .collect();

    let c_brief = ctrl.clone();
    let c_studio = ctrl.clone();
    let c_harness = ctrl.clone();
    let c_activity = ctrl.clone();

    let shortcuts = div()
        .w_full()
        .max_w(px(crate::ui::horizon::SCENE_MAX_WIDTH))
        .pt(px(22.0))
        .flex()
        .flex_row()
        .gap(px(10.0))
        .child(horizon_shortcut(
            "home-briefing",
            IconName::Sun,
            "Briefing",
            palette.primary,
            palette,
            move || {
                c_brief.send_user_message(
                    "Give me a daily briefing of my calendar, tasks, and alerts.".into(),
                )
            },
        ))
        .child(horizon_shortcut(
            "home-studio",
            IconName::Sparkles,
            "Studio",
            palette.secondary,
            palette,
            move || {
                c_studio.send_user_message(
                    "Open an interactive gestu-ui card that helps me plan my top three priorities today."
                        .into(),
                )
            },
        ))
        .child(horizon_shortcut(
            "home-harness",
            IconName::SquarePen,
            "Harness",
            palette.tertiary,
            palette,
            move || {
                *c_harness.active_route.write().expect("r") = crate::state::AppRoute::Harness;
            },
        ))
        .child(horizon_shortcut(
            "home-activity",
            IconName::Gauge,
            "Activity",
            palette.on_surface_variant,
            palette,
            move || {
                *c_activity.active_route.write().expect("r") = crate::state::AppRoute::Activity;
            },
        ));

    let line_col = hairline(palette);
    let recents = (!recent.is_empty()).then(|| {
        let mut row = div()
            .w_full()
            .max_w(px(680.0))
            .px(px(14.0))
            .py(px(10.0))
            .rounded_t(px(24.0))
            .border_1()
            .border_b_0()
            .border_color(line_col)
            .bg(argb_to_hsla(palette.surface_container_low))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_shrink_0()
                    .pr(px(4.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("Recent chats"),
            );
        for (cid, title) in recent {
            let c_jump = ctrl.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("horizon-recent-{cid}")))
                    .cursor_pointer()
                    .min_w_0()
                    .max_w(px(190.0))
                    .px(px(11.0))
                    .py(px(6.0))
                    .rounded(px(999.0))
                    .bg(argb_to_hsla(palette.surface_container))
                    .border_1()
                    .border_color(line_col)
                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_background))
                    .on_click(move |_, _, cx| {
                        c_jump.select_conversation(&cid);
                        cx.refresh_windows();
                    })
                    .child(title),
            );
        }
        row
    });

    div()
        .id("horizon-home")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .items_center()
        .child(div().flex_1().min_h(px(24.0)))
        .child(
            div()
                .px(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(26.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(greeting),
                )
                .child(
                    div()
                        .text_size(px(15.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(line),
                ),
        )
        .child(
            div()
                .relative()
                .w_full()
                .max_w(px(crate::ui::horizon::SCENE_MAX_WIDTH))
                .px(px(12.0))
                .pt(px(30.0))
                .children(preload.into_iter().map(|f| {
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size(px(2.0))
                        .opacity(0.0)
                        .child(img(ImageSource::Image(f)).size(px(2.0)))
                }))
                .child(
                    img(ImageSource::Image(scene))
                        .w_full()
                        .h(px(crate::ui::horizon::SCENE_MAX_WIDTH * crate::ui::horizon::scene_aspect()))
                        .object_fit(ObjectFit::Contain),
                ),
        )
        // The composer on the waterline, directly under the scene.
        .child(div().w_full().max_w(px(860.0)).pt(px(4.0)).child(composer_block))
        .child(div().w_full().flex().justify_center().px(px(24.0)).child(shortcuts))
        .child(div().flex_1().min_h(px(16.0)))
        .when_some(recents, |el, r| el.child(r))
}

/// One Home shortcut: an embossed iron plate with a coloured glyph, and its name under it.
fn horizon_shortcut(
    id: &'static str,
    glyph: IconName,
    label: &'static str,
    tint: u32,
    palette: &GestuPalette,
    on_click: impl Fn() + 'static,
) -> impl IntoElement {
    use gpui_kit::{linear_color_stop, linear_gradient};
    let face = linear_gradient(
        180.0,
        linear_color_stop(argb_to_hsla(palette.surface_container_highest), 0.0),
        linear_color_stop(argb_to_hsla(palette.surface_container_low), 1.0),
    );
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(7.0))
        .on_click(move |_, _, cx| {
            on_click();
            cx.refresh_windows();
        })
        .child(
            div()
                .w(px(48.0))
                .h(px(48.0))
                .rounded(px(13.0))
                .bg(face)
                .border_1()
                .border_color(argb_alpha(0xFF00_0000, 0.45))
                .border_t_1()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.border_color(argb_alpha(tint, 0.6)))
                .child(
                    div()
                        .w_full()
                        .h_full()
                        .rounded(px(12.0))
                        .border_t_1()
                        .border_b_2()
                        .border_color(argb_alpha(0xFFFF_FFFF, 0.06))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(crate::icons::icon(glyph, px(22.0), argb_to_hsla(tint))),
                ),
        )
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(label),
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
        // The engine's own decode speed when it reported one (llama-server timings); dividing
        // output by the whole turn would count model load and prompt reading as generation.
        let reported = extra_tel.map(|t| t.tok_per_sec).filter(|v| *v > 0.0);
        if let Some(tps) = reported {
            chips.push(format!("{tps:.1} tok/s"));
        } else if s.duration_ms > 0 && s.output_tokens > 0 {
            let tps = (s.output_tokens as f64) / (s.duration_ms as f64 / 1000.0);
            chips.push(format!("{tps:.1} tok/s"));
        }
        // Cached tokens are summed over every request in the turn (each tool round-trip re-reads
        // the prompt), so compare them with the turn's summed input, not the last request's.
        let cache_hit = extra_tel.map(|t| t.cache_hit_tokens).unwrap_or(0);
        let turn_input = extra_tel
            .map(|t| t.input_tokens)
            .unwrap_or(0)
            .max(s.input_tokens);
        if cache_hit > 0 && turn_input > 0 {
            let pct = ((cache_hit as f64 / turn_input as f64) * 100.0).round().min(100.0) as i64;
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
