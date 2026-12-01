use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use gestu_storage::models::ChatRole;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::{
    AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, Focusable as _, FontWeight,
    ImageSource, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ObjectFit,
    ParentElement, Pixels, Point, Render, StatefulInteractiveElement, Styled, StyledImage as _,
    Window, WindowAppearance, div, img, prelude::FluentBuilder as _, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::state::{AppController, AppRoute, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline, sync_gpui_theme};
use crate::ui::activity::render_activity;
use crate::ui::chat::{ChatCallbacks, StartEditFn, render_chat};
use crate::ui::settings::{SettingsInputs, render_settings};
use crate::ui::sidebar::{
    SidebarCallbacks, StartRenameFn, export_conversation_with_dialog, render_sidebar,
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
    },
    ChatMessage {
        index: usize,
        role: ChatRole,
        text: String,
        is_error: bool,
    },
}

#[derive(Clone)]
struct ActiveContextMenu {
    position: Point<Pixels>,
    kind: ContextMenuKind,
}

pub struct GestuShell {
    ctrl: Arc<AppController>,
    sidebar_search: Entity<InputState>,
    composer: Entity<TextareaState>,
    settings_inputs: SettingsInputs,
    expanded_reasoning: Arc<Mutex<HashSet<String>>>,
    dynamic_ui_inputs: Arc<Mutex<HashMap<String, Entity<InputState>>>>,
    editing_message: EditingSlot,
    renaming_conversation: RenamingSlot,
    lightbox_image: LightboxSlot,
    context_menu: Arc<Mutex<Option<ActiveContextMenu>>>,
    status_banner: Option<String>,
    _subscriptions: Vec<gpui_kit::Subscription>,
}

impl GestuShell {
    pub fn new(ctrl: Arc<AppController>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sidebar_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search chats... (Ctrl+K)"));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 5)
                .placeholder("Message Gestu (Enter to send, Shift+Enter for newline)...")
        });

        let active_inst = ctrl.active_service_instance();
        let (init_key, init_model, init_base) = if let Some(inst) = active_inst {
            (
                ctrl.settings.instance_api_key(&inst.instance_id),
                ctrl.settings.instance_model_id(&inst.instance_id),
                ctrl.settings.instance_base_url(&inst.instance_id),
            )
        } else {
            (String::new(), String::new(), String::new())
        };

        let settings_inputs = SettingsInputs {
            search: cx.new(|cx| InputState::new(window, cx).placeholder("Filter settings...")),
            provider_api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(init_key)
                    .masked(true)
                    .placeholder("API Key")
            }),
            provider_model: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(init_model)
                    .placeholder("Model ID")
            }),
            provider_base_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(init_base)
                    .placeholder("Custom Base URL (optional)")
            }),
            pro_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("GESTU-XXXXX-XXXXX-XXXXX-XXXXX, GESTU1...., or sk-...")
            }),
            soul_editor: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.soul_text())
                    .placeholder("System Soul prompt...")
            }),
            mcp_name: cx.new(|cx| InputState::new(window, cx).placeholder("Server Name")),
            mcp_url: cx.new(|cx| InputState::new(window, cx).placeholder("https://.../mcp")),
            custom_primary: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.custom_theme_primary_hex())
                    .placeholder("#64B2FF")
            }),
            custom_secondary: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.custom_theme_secondary_hex())
                    .placeholder("#7CE8B4")
            }),
            custom_bg: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.custom_theme_background_hex())
                    .placeholder("#10131A")
            }),
        };

        let comp_clone = composer.clone();
        let ctrl_enter = ctrl.clone();
        let enter_sub = cx.subscribe_in(
            &composer,
            window,
            move |_this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } = ev
                {
                    let text = comp_clone.read(cx).value().to_string();
                    if !text.trim().is_empty() {
                        comp_clone.update(cx, |st, c| st.set_value("", window, c));
                        ctrl_enter.send_user_message(text);
                    }
                }
            },
        );

        let search_sub =
            cx.subscribe_in(&sidebar_search, window, |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            });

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

        // Background async UI notification bridge (coalesces consecutive Refresh bursts)
        if let Some(mut ui_rx) = ctrl.ui_rx.lock().expect("ui_rx").take() {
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
                                    *this.ctrl.active_route.write().expect("r") = *r;
                                }
                                UiNotification::NewChat => {
                                    this.ctrl.new_conversation();
                                }
                                UiNotification::StatusMessage(msg) => {
                                    this.status_banner = Some(msg.clone());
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
            composer,
            settings_inputs,
            expanded_reasoning: Arc::new(Mutex::new(HashSet::new())),
            dynamic_ui_inputs: Arc::new(Mutex::new(HashMap::new())),
            editing_message: Arc::new(Mutex::new(None)),
            renaming_conversation: Arc::new(Mutex::new(None)),
            lightbox_image: Arc::new(Mutex::new(None)),
            context_menu: Arc::new(Mutex::new(None)),
            status_banner: None,
            _subscriptions: vec![enter_sub, search_sub, s_search_sub],
        }
    }
}

impl Drop for GestuShell {
    fn drop(&mut self) {
        self.ctrl.flush_pending_geometry();
    }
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
        let active_route = *self.ctrl.active_route.read().expect("route");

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
        let expanded = self.expanded_reasoning.lock().expect("exp").clone();
        let expanded_ref = self.expanded_reasoning.clone();
        let sidebar_search = self.sidebar_search.clone();
        let ctrl = self.ctrl.clone();
        let status_banner = self.status_banner.clone();
        let editing_snapshot = self.editing_message.lock().expect("edit").clone();
        let renaming_snapshot = self.renaming_conversation.lock().expect("ren").clone();
        let lightbox_snapshot = self.lightbox_image.lock().expect("lb").clone();
        let ctx_menu_snapshot = self.context_menu.lock().expect("ctx").clone();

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
                *ren_slot_start.lock().expect("ren") = Some((cid, ent));
                app.refresh_windows();
            }),
            on_commit_rename: Arc::new(move |app| {
                let item = ren_slot_commit.lock().expect("ren").take();
                if let Some((cid, ent)) = item {
                    let title = ent.read(app).value().to_string();
                    ctrl_ren_commit.rename_conversation(&cid, &title);
                }
                app.refresh_windows();
            }),
            on_cancel_rename: Arc::new(move |app| {
                *ren_slot_cancel.lock().expect("ren") = None;
                app.refresh_windows();
            }),
            on_open_context_menu: Arc::new(move |pos, id, title, is_pinned, app| {
                *ctx_slot_sidebar.lock().expect("ctx") = Some(ActiveContextMenu {
                    position: pos,
                    kind: ContextMenuKind::SidebarConversation {
                        id,
                        title,
                        is_pinned,
                    },
                });
                app.refresh_windows();
            }),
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
                let mut guard = expanded_ref.lock().expect("exp");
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
                *edit_slot_start.lock().expect("edit") = Some((idx, ent));
                app.refresh_windows();
            }),
            on_commit_edit: Arc::new(move |app| {
                let item = edit_slot_commit.lock().expect("edit").take();
                if let Some((idx, ent)) = item {
                    let text = ent.read(app).value().to_string();
                    ctrl_edit_commit.edit_and_resend_message(idx, text);
                }
                app.refresh_windows();
            }),
            on_cancel_edit: Arc::new(move |app| {
                *edit_slot_cancel.lock().expect("edit") = None;
                app.refresh_windows();
            }),
            on_open_image_preview: Arc::new(move |label, img_h, app| {
                *lb_slot_open.lock().expect("lb") = Some((label, img_h));
                app.refresh_windows();
            }),
            on_open_context_menu: Arc::new(move |pos, index, _id, role, text, is_error, app| {
                *ctx_slot_chat.lock().expect("ctx") = Some(ActiveContextMenu {
                    position: pos,
                    kind: ContextMenuKind::ChatMessage {
                        index,
                        role,
                        text,
                        is_error,
                    },
                });
                app.refresh_windows();
            }),
        };

        // Keyboard shortcut handler state clones
        let ctrl_kb = ctrl.clone();
        let search_kb = sidebar_search.clone();
        let lb_kb = self.lightbox_image.clone();
        let ctx_kb = self.context_menu.clone();
        let edit_kb = self.editing_message.clone();
        let ren_kb = self.renaming_conversation.clone();

        let sidebar_el = render_sidebar(
            &ctrl,
            &palette,
            &sidebar_search,
            renaming_snapshot.as_ref(),
            &sidebar_callbacks,
            cx,
        );

        let main_el = match active_route {
            AppRoute::Chat => render_chat(
                &ctrl,
                &palette,
                &composer,
                &expanded,
                editing_snapshot.as_ref(),
                &self.dynamic_ui_inputs,
                &chat_callbacks,
                window,
                cx,
            )
            .into_any_element(),
            AppRoute::Activity => render_activity(&ctrl, &palette).into_any_element(),
            AppRoute::Settings => render_settings(
                &ctrl,
                &palette,
                &self.settings_inputs,
                status_banner.as_deref(),
                cx,
            )
            .into_any_element(),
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

        // Full-size Image Lightbox Modal Overlay
        let lb_slot_close = self.lightbox_image.clone();
        let lb_slot_close_btn = self.lightbox_image.clone();
        let lightbox_el = lightbox_snapshot.map(|(label, img_h)| {
            let line = hairline(&palette);
            div()
                .id("lightbox-backdrop")
                .absolute()
                .inset_0()
                .bg(argb_alpha(0xFF00_0000, 0.78))
                .flex()
                .items_center()
                .justify_center()
                .p(px(32.0))
                .on_click(move |_, _, app| {
                    *lb_slot_close.lock().expect("lb") = None;
                    app.refresh_windows();
                })
                .child(
                    div()
                        .id("lightbox-card")
                        .max_w(px(900.0))
                        .max_h(px(700.0))
                        .rounded(px(14.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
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
                                .border_b_1()
                                .border_color(line)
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
                                    div()
                                        .id("lightbox-close-btn")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(7.0))
                                        .bg(argb_to_hsla(palette.surface_container_high))
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .on_click(move |_, _, app| {
                                            *lb_slot_close_btn.lock().expect("lb") = None;
                                            app.refresh_windows();
                                        })
                                        .child("Close (Esc)"),
                                ),
                        )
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

        div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .font_family("Plus Jakarta Sans")
            .bg(argb_to_hsla(palette.background))
            .text_color(argb_to_hsla(palette.on_background))
            .capture_key_down(move |ev: &KeyDownEvent, window, app| {
                let key = ev.keystroke.key.as_str();
                let ctrl_mod = ev.keystroke.modifiers.control;
                let shift_mod = ev.keystroke.modifiers.shift;
                let alt_mod = ev.keystroke.modifiers.alt;

                if ctrl_mod && !alt_mod && !shift_mod {
                    match key {
                        "n" => {
                            ctrl_kb.new_conversation();
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "k" => {
                            let fh = search_kb.read(app).focus_handle(app);
                            fh.focus(window, app);
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
                        }
                        "," => {
                            *ctrl_kb.active_route.write().expect("r") = AppRoute::Settings;
                            app.refresh_windows();
                            app.stop_propagation();
                            return;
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
                    if lb_kb.lock().expect("lb").take().is_some()
                        || ctx_kb.lock().expect("ctx").take().is_some()
                        || edit_kb.lock().expect("edit").take().is_some()
                        || ren_kb.lock().expect("ren").take().is_some()
                    {
                        app.refresh_windows();
                        app.stop_propagation();
                    } else if ctrl_kb.is_streaming.load(Ordering::SeqCst) {
                        ctrl_kb.stop_streaming();
                        app.refresh_windows();
                        app.stop_propagation();
                    }
                }
            })
            .child(sidebar_el)
            .child(main_el)
            .when_some(ctx_menu_el, |el, menu| el.child(menu))
            .when_some(lightbox_el, |el, modal| el.child(modal))
    }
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
    let max_x = (f32::from(win_size.width) - 210.0).max(8.0);
    let max_y = (f32::from(win_size.height) - 190.0).max(8.0);
    let left_px = f32::from(menu.position.x).clamp(8.0, max_x);
    let top_px = f32::from(menu.position.y).clamp(8.0, max_y);

    let dismiss_bg = menu_slot.clone();
    let dismiss_right = menu_slot.clone();

    let mut card = div()
        .id("ctx-menu-card")
        .absolute()
        .left(px(left_px))
        .top(px(top_px))
        .w(px(196.0))
        .p(px(5.0))
        .rounded(px(10.0))
        .bg(argb_to_hsla(palette.surface_container_high))
        .border_1()
        .border_color(line)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_click(|_, _, app| app.stop_propagation());

    match menu.kind {
        ContextMenuKind::SidebarConversation {
            id,
            title,
            is_pinned,
        } => {
            let m1 = menu_slot.clone();
            let id1 = id.clone();
            let t1 = title.clone();
            card = card.child(ctx_menu_item("ctx-ren", "Rename", false, palette, move |w, app| {
                *m1.lock().expect("ctx") = None;
                on_start_rename(id1.clone(), t1.clone(), w, app);
            }));

            let m2 = menu_slot.clone();
            let c2 = ctrl.clone();
            let id2 = id.clone();
            card = card.child(ctx_menu_item(
                "ctx-pin",
                if is_pinned { "Unpin" } else { "Pin to top" },
                false,
                palette,
                move |_, app| {
                    *m2.lock().expect("ctx") = None;
                    c2.toggle_pin_conversation(&id2);
                    app.refresh_windows();
                },
            ));

            let m3 = menu_slot.clone();
            let c3 = ctrl.clone();
            let id3 = id.clone();
            let t3 = title.clone();
            card = card.child(ctx_menu_item(
                "ctx-exp",
                "Export Markdown...",
                false,
                palette,
                move |_, app| {
                    *m3.lock().expect("ctx") = None;
                    export_conversation_with_dialog(&c3, &id3, &t3);
                    app.refresh_windows();
                },
            ));

            let m4 = menu_slot.clone();
            let c4 = ctrl.clone();
            card = card.child(ctx_menu_item(
                "ctx-del",
                "Delete",
                true,
                palette,
                move |_, app| {
                    *m4.lock().expect("ctx") = None;
                    c4.delete_conversation_with_undo(&id);
                    app.refresh_windows();
                },
            ));
        }
        ContextMenuKind::ChatMessage {
            index,
            role,
            text,
            is_error,
        } => {
            let m1 = menu_slot.clone();
            let copy_txt = text.clone();
            card = card.child(ctx_menu_item("ctx-msg-copy", "Copy message", false, palette, move |_, app| {
                *m1.lock().expect("ctx") = None;
                app.write_to_clipboard(ClipboardItem::new_string(copy_txt.clone()));
                app.refresh_windows();
            }));

            if role == ChatRole::User {
                let m2 = menu_slot.clone();
                let edit_txt = text.clone();
                card = card.child(ctx_menu_item(
                    "ctx-msg-edit",
                    "Edit & Resend",
                    false,
                    palette,
                    move |w, app| {
                        *m2.lock().expect("ctx") = None;
                        on_start_edit(index, edit_txt.clone(), w, app);
                    },
                ));
            } else if role == ChatRole::Assistant {
                let m2 = menu_slot.clone();
                let c2 = ctrl.clone();
                card = card.child(ctx_menu_item(
                    "ctx-msg-regen",
                    if is_error { "Retry turn" } else { "Regenerate" },
                    false,
                    palette,
                    move |_, app| {
                        *m2.lock().expect("ctx") = None;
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
                "ctx-msg-branch",
                "Branch from here",
                false,
                palette,
                move |_, app| {
                    *m3.lock().expect("ctx") = None;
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
            *dismiss_bg.lock().expect("ctx") = None;
            app.refresh_windows();
        })
        .on_mouse_down(MouseButton::Right, move |_, _, app| {
            *dismiss_right.lock().expect("ctx") = None;
            app.refresh_windows();
        })
        .child(card)
}

fn ctx_menu_item(
    id: &'static str,
    label: &'static str,
    danger: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let fg = if danger {
        argb_to_hsla(palette.error)
    } else {
        argb_to_hsla(palette.on_background)
    };
    let hover_bg = if danger {
        argb_alpha(palette.error_container, 0.7)
    } else {
        argb_alpha(palette.on_background, 0.08)
    };
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .hover(move |s| s.bg(hover_bg))
        .text_size(px(12.5))
        .text_color(fg)
        .on_click(move |_, window, app| on_click(window, app))
        .child(label)
}
