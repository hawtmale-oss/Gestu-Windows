use std::sync::Arc;

use gestu_storage::models::{Conversation, ConversationFolder};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    Entity, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use uuid::Uuid;

use crate::state::{AppController, AppRoute};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline, parse_hex_argb};

pub type StartRenameFn = Arc<dyn Fn(String, String, &mut Window, &mut gpui_kit::App) + 'static>;
pub type OpenSidebarContextMenuFn =
    Arc<dyn Fn(Point<Pixels>, String, String, bool, Option<String>, &mut gpui_kit::App) + 'static>;

pub struct SidebarCallbacks {
    pub on_start_rename: StartRenameFn,
    pub on_commit_rename: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_cancel_rename: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_toggle_folders: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_open_context_menu: OpenSidebarContextMenuFn,
}

const FOLDER_PALETTE: &[&str] = &[
    "#64B2FF", "#7CE8B4", "#E8C879", "#DB9BFF", "#FF9F5A", "#F58B96",
];

#[allow(clippy::too_many_arguments)]
pub fn render_sidebar(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    search_input: &Entity<InputState>,
    new_folder_input: &Entity<InputState>,
    folders_expanded: bool,
    renaming: Option<&(String, Entity<InputState>)>,
    callbacks: &SidebarCallbacks,
    cx_app: &gpui_kit::App,
) -> impl IntoElement + use<> {
    let query = search_input.read(cx_app).value().trim().to_string();
    let active_route = *ctrl.active_route.read().expect("route");
    let current_id = ctrl.current_conversation_id.read().expect("cid").clone();
    let selected_folder = ctrl.selected_folder_id.read().expect("sf").clone();
    let folders = ctrl.folders();
    let undo_title = ctrl.active_undo_delete_title();

    // Full-text SQLCipher search when query is non-empty; otherwise zero-clone Arc snapshot
    let all_cached = Arc::clone(&*ctrl.saved_conversations.read().expect("convs"));
    let search_results: Option<Vec<Conversation>> = if query.is_empty() {
        None
    } else {
        Some(ctrl.search_conversations(&query))
    };
    let source_slice: &[Conversation] = match &search_results {
        Some(v) => v.as_slice(),
        None => all_cached.as_slice(),
    };

    let mut filtered: Vec<&Conversation> = source_slice
        .iter()
        .filter(|c| match &selected_folder {
            Some(fid) => c.folder_id.as_deref() == Some(fid.as_str()),
            None => true,
        })
        .collect();
    filtered.sort_by_key(|c| std::cmp::Reverse(c.pinned));

    let active_folder_label = selected_folder
        .as_deref()
        .and_then(|fid| folders.iter().find(|f| f.id == fid))
        .map(|f| (f.name.clone(), parse_hex_argb(&f.color_hex)))
        .unwrap_or_else(|| (format!("All chats ({})", all_cached.len()), None));

    let ctrl_new = ctrl.clone();
    let ctrl_undo = ctrl.clone();
    let ctrl_nav_chat = ctrl.clone();
    let ctrl_nav_harness = ctrl.clone();
    let ctrl_nav_act = ctrl.clone();
    let ctrl_nav_set = ctrl.clone();
    let ctrl_all_folder = ctrl.clone();
    let ctrl_add_folder = ctrl.clone();
    let new_folder_read = new_folder_input.clone();
    let new_folder_clear = new_folder_input.clone();
    let on_toggle_folders = callbacks.on_toggle_folders.clone();
    let next_color_idx = folders.len() % FOLDER_PALETTE.len();
    let line = hairline(palette);

    div()
        .w(px(260.0))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(palette.surface_container_low))
        .border_r_1()
        .border_color(line)
        // Brand, Search & Folder Selector
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .px(px(14.0))
                .pt(px(16.0))
                .pb(px(10.0))
                .border_b_1()
                .border_color(line)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(17.0))
                                .font_family("Cinzel")
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.primary))
                                .child("GESTU"),
                        )
                        .child(
                            div()
                                .id("new-chat-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(8.0))
                                .bg(argb_to_hsla(palette.surface_container_high))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_highest)))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .on_click(move |_, _, cx| {
                                    ctrl_new.new_conversation();
                                    cx.refresh_windows();
                                })
                                .child("+ New"),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .rounded(px(10.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .px(px(8.0))
                        .py(px(1.0))
                        .child(
                            Input::new(search_input)
                                .appearance(false)
                                .bordered(false)
                                .cleanable(true),
                        ),
                )
                // Folders Dropdown Trigger
                .child(
                    div()
                        .id("folder-dropdown-toggle")
                        .cursor_pointer()
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .on_click(move |_, _, cx| on_toggle_folders(cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .when_some(active_folder_label.1, |el, argb| {
                                    el.child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .flex_shrink_0()
                                            .rounded(px(999.0))
                                            .bg(argb_to_hsla(argb)),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(active_folder_label.0),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(if folders_expanded { "▴" } else { "▾" }),
                        ),
                )
                // Collapsible Folder List + Create Folder
                .when(folders_expanded, |el| {
                    let mut panel = div()
                        .w_full()
                        .p(px(8.0))
                        .rounded(px(10.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("folder-opt-all")
                                .cursor_pointer()
                                .w_full()
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .when(selected_folder.is_none(), |d| {
                                    d.bg(argb_alpha(palette.primary, 0.14))
                                })
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                                .flex()
                                .flex_row()
                                .justify_between()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_background))
                                .on_click(move |_, _, cx| {
                                    *ctrl_all_folder.selected_folder_id.write().expect("sf") = None;
                                    cx.refresh_windows();
                                })
                                .child("All chats")
                                .child(format!("{}", all_cached.len())),
                        );

                    for folder in &folders {
                        let fid_sel = folder.id.clone();
                        let fid_del = folder.id.clone();
                        let c_sel = ctrl.clone();
                        let c_del = ctrl.clone();
                        let count = all_cached
                            .iter()
                            .filter(|c| c.folder_id.as_deref() == Some(folder.id.as_str()))
                            .count();
                        let dot_col =
                            parse_hex_argb(&folder.color_hex).unwrap_or(palette.primary);
                        let is_act = selected_folder.as_deref() == Some(folder.id.as_str());

                        panel = panel.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("folder-opt-{}", folder.id)))
                                        .cursor_pointer()
                                        .flex_1()
                                        .min_w_0()
                                        .px(px(8.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .when(is_act, |d| d.bg(argb_alpha(palette.primary, 0.14)))
                                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .on_click(move |_, _, cx| {
                                            *c_sel.selected_folder_id.write().expect("sf") =
                                                Some(fid_sel.clone());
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
                                                .child(
                                                    div()
                                                        .w(px(7.0))
                                                        .h(px(7.0))
                                                        .flex_shrink_0()
                                                        .rounded(px(999.0))
                                                        .bg(argb_to_hsla(dot_col)),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(12.0))
                                                        .text_color(argb_to_hsla(
                                                            palette.on_background,
                                                        ))
                                                        .child(folder.name.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(argb_to_hsla(
                                                    palette.on_surface_variant,
                                                ))
                                                .child(format!("{count}")),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("folder-del-{}", folder.id)))
                                        .cursor_pointer()
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .rounded(px(5.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(argb_to_hsla(palette.error_container)))
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .on_click(move |_, _, cx| {
                                            c_del.delete_folder(&fid_del);
                                            cx.refresh_windows();
                                        })
                                        .child("×"),
                                ),
                        );
                    }

                    // Inline Create Folder Row
                    panel = panel.child(
                        div()
                            .w_full()
                            .pt(px(4.0))
                            .border_t_1()
                            .border_color(line)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .rounded(px(6.0))
                                    .bg(argb_to_hsla(palette.surface_container_low))
                                    .border_1()
                                    .border_color(line)
                                    .px(px(6.0))
                                    .child(
                                        Input::new(new_folder_input)
                                            .appearance(false)
                                            .bordered(false),
                                    ),
                            )
                            .child(
                                div()
                                    .id("folder-create-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(argb_to_hsla(palette.primary))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary))
                                    .on_click(move |_, window, cx| {
                                        let name =
                                            new_folder_read.read(cx).value().trim().to_string();
                                        if !name.is_empty() {
                                            ctrl_add_folder.upsert_folder(ConversationFolder {
                                                id: Uuid::new_v4().to_string(),
                                                name,
                                                color_hex: FOLDER_PALETTE[next_color_idx]
                                                    .to_string(),
                                            });
                                            new_folder_clear.update(cx, |st, cx_in| {
                                                st.set_value("", window, cx_in);
                                            });
                                            cx.refresh_windows();
                                        }
                                    })
                                    .child("+"),
                            ),
                    );

                    el.child(panel)
                }),
        )
        // Scrollable Conversation List
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .px(px(10.0))
                .py(px(8.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .when(filtered.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(10.0))
                            .py(px(16.0))
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(if query.is_empty() {
                                "No chats in this folder"
                            } else {
                                "No matching conversations"
                            }),
                    )
                })
                .children(filtered.into_iter().take(60).map(|conv| {
                    let is_selected = conv.id == current_id && active_route == AppRoute::Chat;
                    let is_renaming = renaming.is_some_and(|(rid, _)| rid == &conv.id);
                    let is_pinned = conv.pinned;

                    if is_renaming
                        && let Some((_, rename_input)) = renaming
                    {
                        let on_commit = callbacks.on_commit_rename.clone();
                        let on_cancel = callbacks.on_cancel_rename.clone();
                        return div()
                            .w_full()
                            .min_w_0()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(10.0))
                            .bg(argb_to_hsla(palette.surface_container))
                            .border_1()
                            .border_color(argb_to_hsla(palette.primary))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(Input::new(rename_input).appearance(false).bordered(false))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_end()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ren-cancel-{}",
                                                conv.id
                                            )))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .text_size(px(11.5))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .hover(|s| {
                                                s.bg(argb_alpha(palette.on_background, 0.06))
                                            })
                                            .on_click(move |_, _, cx| on_cancel(cx))
                                            .child("Cancel"),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ren-save-{}",
                                                conv.id
                                            )))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(argb_to_hsla(palette.primary))
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_primary))
                                            .on_click(move |_, _, cx| on_commit(cx))
                                            .child("Save"),
                                    ),
                            );
                    }

                    let cid_sel = conv.id.clone();
                    let cid_del = conv.id.clone();
                    let cid_exp = conv.id.clone();
                    let cid_ren = conv.id.clone();
                    let cid_ctx = conv.id.clone();
                    let folder_for_ctx = conv.folder_id.clone();
                    let folder_dot = conv
                        .folder_id
                        .as_deref()
                        .and_then(|fid| folders.iter().find(|f| f.id == fid))
                        .and_then(|f| parse_hex_argb(&f.color_hex));
                    let ctrl_sel = ctrl.clone();
                    let ctrl_del = ctrl.clone();
                    let ctrl_exp = ctrl.clone();
                    let on_start_ren = callbacks.on_start_rename.clone();
                    let on_ctx_menu = callbacks.on_open_context_menu.clone();

                    let title_text = if conv.title.trim().is_empty() {
                        "Untitled chat".to_string()
                    } else {
                        conv.title.clone()
                    };
                    let title_for_ren = title_text.clone();
                    let title_for_ctx = title_text.clone();
                    let title_for_exp = title_text.clone();
                    let msg_count = conv.messages.len();

                    let mut row = div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(10.0))
                        .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                            on_ctx_menu(
                                ev.position,
                                cid_ctx.clone(),
                                title_for_ctx.clone(),
                                is_pinned,
                                folder_for_ctx.clone(),
                                cx,
                            );
                        });

                    if is_selected {
                        row = row
                            .bg(argb_alpha(
                                palette.primary,
                                if palette.dark { 0.14 } else { 0.12 },
                            ))
                            .border_1()
                            .border_color(argb_alpha(palette.primary, 0.25));
                    } else {
                        row = row.hover(|s| s.bg(argb_alpha(palette.on_background, 0.05)));
                    }

                    row.child(
                        div()
                            .id(SharedString::from(format!("conv-sel-{}", conv.id)))
                            .cursor_pointer()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_click(move |_, _, cx| {
                                ctrl_sel.select_conversation(&cid_sel);
                                cx.refresh_windows();
                            })
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .when(is_pinned, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.5))
                                                .text_color(argb_to_hsla(palette.primary))
                                                .child("📌"),
                                        )
                                    })
                                    .when_some(folder_dot, |el, dot| {
                                        el.child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .flex_shrink_0()
                                                .rounded(px(999.0))
                                                .bg(argb_to_hsla(dot)),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.0))
                                            .font_weight(if is_selected {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(title_text),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(format!("{msg_count} messages")),
                            ),
                    )
                    .when(is_selected, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ren-{}", conv.id)))
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .on_click(move |_, window, cx| {
                                            on_start_ren(
                                                cid_ren.clone(),
                                                title_for_ren.clone(),
                                                window,
                                                cx,
                                            );
                                        })
                                        .child("✎"),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("exp-{}", conv.id)))
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                        .text_size(px(11.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .on_click(move |_, _, cx| {
                                            export_conversation_with_dialog(
                                                &ctrl_exp,
                                                &cid_exp,
                                                &title_for_exp,
                                                cx,
                                            );
                                        })
                                        .child("↓"),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("del-{}", conv.id)))
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(argb_to_hsla(palette.error_container)))
                                        .text_size(px(13.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .on_click(move |_, _, cx| {
                                            ctrl_del.delete_conversation_with_undo(&cid_del);
                                            cx.refresh_windows();
                                        })
                                        .child("×"),
                                ),
                        )
                    })
                })),
        )
        // 6-second Undo Delete Banner
        .when_some(undo_title, |el, title| {
            el.child(
                div()
                    .mx(px(10.0))
                    .mb(px(6.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(argb_to_hsla(palette.surface_container_high))
                    .border_1()
                    .border_color(argb_alpha(palette.primary, 0.4))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_background))
                            .child(format!("Deleted \"{title}\"")),
                    )
                    .child(
                        div()
                            .id("undo-delete-conv")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(argb_to_hsla(palette.primary))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_primary))
                            .on_click(move |_, _, cx| {
                                ctrl_undo.undo_last_delete();
                                cx.refresh_windows();
                            })
                            .child("Undo"),
                    ),
            )
        })
        // Bottom Navigation Rail (Chat / Harness / Activity / Settings)
        .child(
            div()
                .p(px(10.0))
                .border_t_1()
                .border_color(line)
                .child(
                    div()
                        .w_full()
                        .p(px(3.0))
                        .rounded(px(10.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .flex()
                        .flex_row()
                        .gap(px(2.0))
                        .child(route_tab(
                            "Chat",
                            active_route == AppRoute::Chat,
                            palette,
                            move || {
                                *ctrl_nav_chat.active_route.write().expect("r") = AppRoute::Chat;
                            },
                        ))
                        .child(route_tab(
                            "Harness",
                            active_route == AppRoute::Harness,
                            palette,
                            move || {
                                *ctrl_nav_harness.active_route.write().expect("r") =
                                    AppRoute::Harness;
                            },
                        ))
                        .child(route_tab(
                            "Activity",
                            active_route == AppRoute::Activity,
                            palette,
                            move || {
                                *ctrl_nav_act.active_route.write().expect("r") =
                                    AppRoute::Activity;
                            },
                        ))
                        .child(route_tab(
                            "Settings",
                            active_route == AppRoute::Settings,
                            palette,
                            move || {
                                *ctrl_nav_set.active_route.write().expect("r") =
                                    AppRoute::Settings;
                            },
                        )),
                ),
        )
}

pub fn export_conversation_with_dialog(
    ctrl: &std::sync::Arc<AppController>,
    id: &str,
    title: &str,
    cx: &mut gpui_kit::App,
) {
    let safe_name: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .to_string();
    let default_name = if safe_name.is_empty() {
        format!("gestu-chat-{}.md", &id[..8.min(id.len())])
    } else {
        format!("{safe_name}.md")
    };
    let ctrl = ctrl.clone();
    let id = id.to_string();
    crate::dialogs::run(
        cx,
        move || {
            rfd::FileDialog::new()
                .set_file_name(&default_name)
                .add_filter("Markdown", &["md"])
                .save_file()
        },
        move |path, _| {
            let _ = ctrl.export_conversation_markdown_to_path(&id, &path);
        },
    );
}

fn route_tab(
    label: &'static str,
    active: bool,
    palette: &GestuPalette,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let mut tab = div()
        .id(SharedString::from(format!("nav-{label}")))
        .cursor_pointer()
        .flex_1()
        .py(px(6.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.5))
        .on_click(move |_, _, cx| {
            on_press();
            cx.refresh_windows();
        });

    if active {
        tab = tab
            .bg(argb_to_hsla(palette.surface_container_highest))
            .font_weight(FontWeight::MEDIUM)
            .text_color(argb_to_hsla(palette.on_background));
    } else {
        tab = tab
            .text_color(argb_to_hsla(palette.on_surface_variant))
            .hover(|s| s.bg(argb_alpha(palette.on_background, 0.05)));
    }

    tab.child(label)
}
