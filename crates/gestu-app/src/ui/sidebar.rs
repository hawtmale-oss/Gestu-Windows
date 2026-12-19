use std::sync::Arc;
use crate::turn_runtime::{read_recover, write_recover};
use std::sync::atomic::Ordering;

use chrono::{DateTime, Local};
use gestu_storage::models::{Conversation, ConversationFolder};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    Entity, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use uuid::Uuid;

use crate::icons::{IconName, icon};
use crate::state::{AppController, AppRoute};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuFolderColor, GestuRadius, GestuSemantics, GestuSpacing, GestuTypeScale,
};

pub type StartRenameFn = Arc<dyn Fn(String, String, &mut Window, &mut gpui_kit::App) + 'static>;
pub type OpenSidebarContextMenuFn =
    Arc<dyn Fn(Point<Pixels>, String, String, bool, Option<String>, &mut gpui_kit::App) + 'static>;

pub struct SidebarCallbacks {
    pub on_start_rename: StartRenameFn,
    pub on_commit_rename: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_cancel_rename: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_toggle_folders: Arc<dyn Fn(&mut gpui_kit::App) + 'static>,
    pub on_open_context_menu: OpenSidebarContextMenuFn,
    /// Opens the help overlay (footer `?` button; window needed to focus
    /// the help search input, like `on_start_rename`).
    pub on_open_help: Arc<dyn Fn(&mut Window, &mut gpui_kit::App) + 'static>,
    pub on_toggle_side_chat: Arc<dyn Fn(&mut Window, &mut gpui_kit::App) + 'static>,
}

// S6a demotions: Today (Ctrl+2, right drawer on Chat) and Studio
// (Ctrl+3) are off the grid — routes remain, nav entries do not.
// Activity + Stats merged into Ledger. Settings stays in the pinned
// footer below. Project and harness controls now live in Chat.
const WORKSPACE_ROUTES: &[(AppRoute, &'static str, IconName)] = &[
    (AppRoute::Chat, "Chat", IconName::MessageSquare),
    (AppRoute::Ledger, "Ledger", IconName::Activity),
];

/// S6a: running-turn marker for a conversation row — `Some("●")` while
/// that conversation's turn runtime is active, else `None`. Pure so the
/// row rendering stays a one-line `when_some`.
pub(crate) fn conversation_active_glyph(is_active: bool) -> Option<&'static str> {
    if is_active { Some("\u{25cf}") } else { None }
}

/// Compact 52 px collapsed rail shown when `sidebar_collapsed == true` on non-Settings routes.
pub fn render_collapsed_sidebar(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
) -> impl IntoElement + use<> {
    let active_route = *read_recover(&ctrl.active_route);
    let line = hairline(palette);
    let ctrl_expand = ctrl.clone();
    let ctrl_new = ctrl.clone();
    let ctrl_settings = ctrl.clone();

    let geom = ctrl.current_geometry();
    if super::chat::compact_nav(geom.width, geom.height) {
        return div().w(px(48.)).h_full().flex_shrink_0().pt(px(9.)).flex().flex_col().items_center()
            .bg(argb_to_hsla(palette.surface_container_low)).border_r_1().border_color(line)
            .child(super::composer::navigation_button(ctrl, palette))
            .child(super::composer::icon_button("compact-chat", IconName::MessageSquare, palette, false, move |_,cx| {
                *write_recover(&ctrl_expand.active_route) = AppRoute::Chat;
                cx.refresh_windows();
            }));
    }
    let mut rail = div()
        .w(px(52.0))
        .flex_shrink_0()
        .h_full()
        .py(px(GestuSpacing::MD))
        .px(px(GestuSpacing::COMPACT))
        .bg(argb_to_hsla(palette.surface_container_low))
        .border_r_1()
        .border_color(line)
        .flex()
        .flex_col()
        .items_center()
        .gap(px(GestuSpacing::COMPACT))
        // Expand Sidebar
        .child(
            div()
                .id("sidebar-expand-btn")
                .cursor_pointer()
                .w(px(36.0))
                .h(px(36.0))
                .rounded(px(GestuRadius::CONTROL))
                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                .flex()
                .items_center()
                .justify_center()
                .on_click(move |_, _, cx| {
                    ctrl_expand.sidebar_collapsed.store(false, Ordering::SeqCst);
                    cx.refresh_windows();
                })
                .child(icon(
                    IconName::PanelLeftOpen,
                    px(16.0),
                    argb_to_hsla(palette.on_surface_variant),
                )),
        )
        // New Chat
        .child(
            div()
                .id("sidebar-collapsed-new")
                .cursor_pointer()
                .w(px(36.0))
                .h(px(36.0))
                .rounded(px(GestuRadius::CONTROL))
                .bg(argb_alpha(palette.primary, 0.14))
                .border_1()
                .border_color(argb_alpha(palette.primary, 0.28))
                .hover(|s| s.bg(argb_alpha(palette.primary, 0.22)))
                .flex()
                .items_center()
                .justify_center()
                .on_click(move |_, _, cx| {
                    ctrl_new.new_conversation();
                    cx.refresh_windows();
                })
                .child(icon(
                    IconName::MessageSquarePlus,
                    px(16.0),
                    argb_to_hsla(palette.primary),
                )),
        )
        .child(div().w(px(24.0)).h(px(1.0)).my(px(4.0)).bg(line));

    for (route, label, ic) in WORKSPACE_ROUTES {
        let is_active = active_route == *route;
        let c_nav = ctrl.clone();
        let target = *route;
        let fg = if is_active {
            argb_to_hsla(palette.on_secondary_container)
        } else {
            argb_to_hsla(palette.on_surface_variant)
        };
        let mut btn = div()
            .id(SharedString::from(format!("rail-nav-{label}")))
            .cursor_pointer()
            .w(px(36.0))
            .h(px(36.0))
            .rounded(px(GestuRadius::CONTROL))
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, _, cx| {
                *write_recover(&c_nav.active_route) = target;
                cx.refresh_windows();
            });
        if is_active {
            btn = btn
                .bg(argb_to_hsla(palette.secondary_container))
                .border_1()
                .border_color(argb_alpha(palette.secondary, 0.55));
        } else {
            btn = btn.hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)));
        }
        rail = rail.child(btn.child(icon(*ic, px(16.0), fg)));
    }

    rail.child(div().flex_1())
        .child(div().w(px(24.0)).h(px(1.0)).my(px(4.0)).bg(line))
        .child(
            div()
                .id("rail-nav-Settings")
                .cursor_pointer()
                .w(px(36.0))
                .h(px(36.0))
                .rounded(px(GestuRadius::CONTROL))
                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                .flex()
                .items_center()
                .justify_center()
                .on_click(move |_, _, cx| {
                    *write_recover(&ctrl_settings.active_route) = AppRoute::Settings;
                    cx.refresh_windows();
                })
                .child(icon(
                    IconName::Settings2,
                    px(16.0),
                    argb_to_hsla(palette.on_surface_variant),
                )),
        )
}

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
    let active_route = *read_recover(&ctrl.active_route);
    let current_id = read_recover(&ctrl.current_conversation_id).clone();
    let selected_folder = read_recover(&ctrl.selected_folder_id).clone();
    let folders = ctrl.folders();
    let undo_title = ctrl.active_undo_delete_title();

    // Full-text SQLCipher search when query is non-empty; cache by (query, saved_conversations Arc
    // identity) so streaming frames never repeat synchronous SQLite FTS queries 40x/sec.
    let all_cached = Arc::clone(&*read_recover(&ctrl.saved_conversations));
    let search_results: Option<Arc<Vec<Conversation>>> = if query.is_empty() {
        None
    } else {
        struct SidebarSearchCache {
            query: String,
            source_ptr: usize,
            source_len: usize,
            results: Arc<Vec<Conversation>>,
        }
        static SEARCH_CACHE: std::sync::Mutex<Option<SidebarSearchCache>> =
            std::sync::Mutex::new(None);
        let source_ptr = Arc::as_ptr(&all_cached) as usize;
        let source_len = all_cached.len();
        let cached_hit = {
            let guard = crate::turn_runtime::lock_recover(&SEARCH_CACHE);
            guard.as_ref().and_then(|c| {
                if c.query == query && c.source_ptr == source_ptr && c.source_len == source_len {
                    Some(Arc::clone(&c.results))
                } else {
                    None
                }
            })
        };
        let resolved = match cached_hit {
            Some(hit) => hit,
            None => {
                let fresh = Arc::new(ctrl.search_conversations(&query));
                *crate::turn_runtime::lock_recover(&SEARCH_CACHE) = Some(SidebarSearchCache {
                    query: query.clone(),
                    source_ptr,
                    source_len,
                    results: Arc::clone(&fresh),
                });
                fresh
            }
        };
        Some(resolved)
    };
    let source_slice: &[Conversation] = match &search_results {
        Some(v) => v.as_slice(),
        None => all_cached.as_slice(),
    };

    // The app creates a draft database row before the first send. Keep it
    // out of history until there is a message or a user-supplied title.
    let in_history = |c: &Conversation| {
        c.pinned || c.folder_id.is_some() || !c.messages.is_empty()
            || c.r#type != Conversation::TYPE_CHAT
            || (!c.title.trim().is_empty() && c.title != "New Chat")
    };
    let mut filtered: Vec<&Conversation> = source_slice
        .iter()
        .filter(|c| in_history(c))
        .filter(|c| match &selected_folder {
            Some(fid) => c.folder_id.as_deref() == Some(fid.as_str()),
            None => true,
        })
        .collect();
    filtered.sort_by_key(|c| std::cmp::Reverse(c.pinned));

    let active_folder_label = selected_folder
        .as_deref()
        .and_then(|fid| folders.iter().find(|f| f.id == fid))
        .map(|f| {
            (
                f.name.clone(),
                Some(GestuFolderColor::resolve_for_stored(&f.color_hex, palette)),
            )
        })
        .unwrap_or_else(|| {
            let n = all_cached.iter().filter(|c| in_history(c)).count();
            (if n == 0 { "All chats".into() } else { format!("All chats ({n})") }, None)
        });

    let ctrl_new = ctrl.clone();
    let ctrl_collapse = ctrl.clone();
    let ctrl_undo = ctrl.clone();
    let ctrl_nav_set = ctrl.clone();
    let ctrl_all_folder = ctrl.clone();
    let ctrl_add_folder = ctrl.clone();
    let new_folder_read = new_folder_input.clone();
    let new_folder_clear = new_folder_input.clone();
    let on_toggle_folders = callbacks.on_toggle_folders.clone();
    let next_folder_color = GestuFolderColor::from_index(folders.len());
    let line = hairline(palette);
    let now_local = Local::now();

    // Build 2-column Workspace Navigation grid (4 routes, 2x2, zero truncation at 260px)
    let mut workspace_grid = div().flex().flex_col().gap(px(4.0));
    for pair in WORKSPACE_ROUTES.chunks(2) {
        let mut row_el = div().w_full().flex().flex_row().gap(px(4.0));
        for &(route, label, ic) in pair {
            let c_nav = ctrl.clone();
            row_el = row_el.child(workspace_nav_button(
                label,
                ic,
                active_route == route,
                palette,
                move || {
                    *write_recover(&c_nav.active_route) = route;
                },
            ));
        }
        workspace_grid = workspace_grid.child(row_el);
    }

    div()
        .w(px(264.0))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(palette.surface_container_low))
        .border_r_1()
        .border_color(line)
        // Brand Header + Workspace Nav + Search & Folders
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::CONTROL))
                .px(px(14.0))
                .pt(px(14.0))
                .pb(px(10.0))
                .border_b_1()
                .border_color(line)
                // Brand row + collapse + New Chat
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(17.0))
                                        .font_family("Cinzel")
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(argb_to_hsla(palette.primary))
                                        .child("GESTU"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("new-chat-btn")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(5.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .bg(argb_to_hsla(palette.surface_container_high))
                                        .border_1()
                                        .border_color(line)
                                        .hover(|s| {
                                            s.bg(argb_to_hsla(palette.surface_container_highest))
                                        })
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .text_size(px(GestuTypeScale::SMALL))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .on_click(move |_, _, cx| {
                                            ctrl_new.new_conversation();
                                            cx.refresh_windows();
                                        })
                                        .child(icon(
                                            IconName::Plus,
                                            px(13.0),
                                            argb_to_hsla(palette.primary),
                                        ))
                                        .child("New"),
                                )
                                .child(
                                    div()
                                        .id("sidebar-collapse-btn")
                                        .cursor_pointer()
                                        .w(px(28.0))
                                        .h(px(28.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.07)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_click(move |_, _, cx| {
                                            ctrl_collapse
                                                .sidebar_collapsed
                                                .store(true, Ordering::SeqCst);
                                            cx.refresh_windows();
                                        })
                                        .child(icon(
                                            IconName::PanelLeftClose,
                                            px(15.0),
                                            argb_to_hsla(palette.on_surface_variant),
                                        )),
                                ),
                        ),
                )
                // Workspace Navigation (2x2 Grid with Frost Selection)
                .child(workspace_grid)
                // Search Input
                .child(
                    div()
                        .w_full()
                        .rounded(px(GestuRadius::CONTROL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .px(px(8.0))
                        .py(px(1.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(
                            IconName::Search,
                            px(13.0),
                            argb_to_hsla(palette.on_surface_variant),
                        ))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(search_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .cleanable(true),
                            ),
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
                        .rounded(px(GestuRadius::SMALL))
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
                                .child(icon(
                                    IconName::FolderOpen,
                                    px(13.0),
                                    argb_to_hsla(
                                        active_folder_label.1.unwrap_or(palette.on_surface_variant),
                                    ),
                                ))
                                .when_some(active_folder_label.1, |el, argb| {
                                    el.child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .flex_shrink_0()
                                            .rounded(px(GestuRadius::PILL))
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
                        .child(icon(
                            if folders_expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            px(13.0),
                            argb_to_hsla(palette.on_surface_variant),
                        )),
                )
                // Collapsible Folder List + Create Folder
                .when(folders_expanded, |el| {
                    let mut panel = div()
                        .w_full()
                        .p(px(8.0))
                        .rounded(px(GestuRadius::CONTROL))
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
                                .rounded(px(GestuRadius::SMALL))
                                .when(selected_folder.is_none(), |d| {
                                    d.bg(argb_to_hsla(palette.secondary_container))
                                        .border_1()
                                        .border_color(argb_alpha(palette.secondary, 0.45))
                                })
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                                .flex()
                                .flex_row()
                                .justify_between()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(if selected_folder.is_none() {
                                    palette.on_secondary_container
                                } else {
                                    palette.on_background
                                }))
                                .on_click(move |_, _, cx| {
                                    *write_recover(&ctrl_all_folder.selected_folder_id) = None;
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
                            GestuFolderColor::resolve_for_stored(&folder.color_hex, palette);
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
                                        .px(px(GestuSpacing::SM))
                                        .py(px(5.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .when(is_act, |d| {
                                            d.bg(argb_to_hsla(palette.secondary_container))
                                                .border_1()
                                                .border_color(argb_alpha(palette.secondary, 0.45))
                                        })
                                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .on_click(move |_, _, cx| {
                                            *write_recover(&c_sel.selected_folder_id) =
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
                                                        .rounded(px(GestuRadius::PILL))
                                                        .bg(argb_to_hsla(dot_col)),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(GestuTypeScale::SMALL))
                                                        .text_color(argb_to_hsla(if is_act {
                                                            palette.on_secondary_container
                                                        } else {
                                                            palette.on_background
                                                        }))
                                                        .child(folder.name.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(GestuTypeScale::CAPTION))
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
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(GestuRadius::SNUG))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(argb_to_hsla(palette.error_container)))
                                        .on_click(move |_, _, cx| {
                                            c_del.delete_folder(&fid_del);
                                            cx.refresh_windows();
                                        })
                                        .child(icon(
                                            IconName::X,
                                            px(12.0),
                                            argb_to_hsla(palette.on_surface_variant),
                                        )),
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
                                    .rounded(px(GestuRadius::SNUG))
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
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .bg(argb_to_hsla(palette.primary))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(move |_, window, cx| {
                                        let name =
                                            new_folder_read.read(cx).value().trim().to_string();
                                        if !name.is_empty() {
                                            ctrl_add_folder.upsert_folder(ConversationFolder {
                                                id: Uuid::new_v4().to_string(),
                                                name,
                                                color_hex: next_folder_color
                                                    .storage_key()
                                                    .to_string(),
                                            });
                                            new_folder_clear.update(cx, |st, cx_in| {
                                                st.set_value("", window, cx_in);
                                            });
                                            cx.refresh_windows();
                                        }
                                    })
                                    .child(icon(
                                        IconName::Plus,
                                        px(13.0),
                                        argb_to_hsla(palette.on_primary),
                                    )),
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
                .gap(px(3.0))
                .when(filtered.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(10.0))
                            .py(px(16.0))
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(if query.is_empty() && selected_folder.is_none() {
                                "Your chats will appear here."
                            } else if query.is_empty() {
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
                            .rounded(px(GestuRadius::CONTROL))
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
                                            .rounded(px(GestuRadius::SNUG))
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
                                            .rounded(px(GestuRadius::SNUG))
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
                        .map(|f| GestuFolderColor::resolve_for_stored(&f.color_hex, palette));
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

                    let (snippet_text, meta_text) = conversation_preview_and_meta(conv, now_local);
                    // S6a: running-turn dot (info color) before the title
                    // while this conversation's turn runtime is active.
                    let active_glyph =
                        conversation_active_glyph(ctrl.runtime_for(&conv.id).is_active());
                    let row_group = SharedString::from(format!("conv-row-{}", conv.id));

                    let mut row = div()
                        .group(row_group.clone())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(GestuSpacing::XS))
                        .px(px(GestuSpacing::CONTROL))
                        .py(px(GestuSpacing::SM))
                        .rounded(px(GestuRadius::CONTROL))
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
                            .bg(argb_to_hsla(palette.secondary_container))
                            .border_1()
                            .border_color(argb_alpha(palette.secondary, 0.45));
                    } else {
                        row = row.hover(|s| s.bg(argb_alpha(palette.on_background, 0.05)));
                    }

                    let title_color = if is_selected {
                        argb_to_hsla(palette.on_secondary_container)
                    } else {
                        argb_to_hsla(palette.on_background)
                    };
                    let sub_color = if is_selected {
                        argb_alpha(palette.on_secondary_container, 0.78)
                    } else {
                        argb_to_hsla(palette.on_surface_variant)
                    };

                    // Subtle hover-revealed per-row action buttons
                    let mut actions_box = div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(2.0));
                    if is_selected {
                        actions_box = actions_box
                            .opacity(0.65)
                            .group_hover(row_group.clone(), |s| s.opacity(1.0));
                    } else {
                        actions_box = actions_box
                            .invisible()
                            .group_hover(row_group.clone(), |s| s.visible());
                    }

                    row.child(
                        div()
                            .id(SharedString::from(format!("conv-sel-{}", conv.id)))
                            .cursor_pointer()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(GestuSpacing::XXS))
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
                                    .gap(px(5.0))
                                    .when(is_pinned, |el| {
                                        el.child(icon(
                                            IconName::Pin,
                                            px(11.0),
                                            argb_to_hsla(palette.primary),
                                        ))
                                    })
                                    .when_some(folder_dot, |el, dot| {
                                        el.child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .flex_shrink_0()
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(argb_to_hsla(dot)),
                                        )
                                    })
                                    .when_some(active_glyph, |el, glyph| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(9.0))
                                                .text_color(argb_to_hsla(
                                                    GestuSemantics::for_palette(palette).status_info,
                                                ))
                                                .child(glyph),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(GestuTypeScale::BODY))
                                            .font_weight(if is_selected {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(title_color)
                                            .child(title_text),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(GestuTypeScale::SMALL))
                                    .text_color(sub_color)
                                    .child(snippet_text),
                            )
                            .when_some(meta_text, |el, meta| {
                                el.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(GestuTypeScale::CAPTION))
                                        .text_color(argb_alpha(palette.on_surface_variant, 0.78))
                                        .child(meta),
                                )
                            }),
                    )
                    .child(
                        actions_box
                            .child(
                                div()
                                    .id(SharedString::from(format!("ren-{}", conv.id)))
                                    .cursor_pointer()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(argb_alpha(palette.on_background, 0.10)))
                                    .on_click(move |_, window, cx| {
                                        on_start_ren(
                                            cid_ren.clone(),
                                            title_for_ren.clone(),
                                            window,
                                            cx,
                                        );
                                    })
                                    .child(icon(IconName::Pencil, px(11.5), sub_color)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("exp-{}", conv.id)))
                                    .cursor_pointer()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(argb_alpha(palette.on_background, 0.10)))
                                    .on_click(move |_, _, cx| {
                                        export_conversation_with_dialog(
                                            &ctrl_exp,
                                            &cid_exp,
                                            &title_for_exp,
                                            cx,
                                        );
                                    })
                                    .child(icon(IconName::Download, px(11.5), sub_color)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("del-{}", conv.id)))
                                    .cursor_pointer()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(GestuRadius::SNUG))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(argb_to_hsla(palette.error_container)))
                                    .on_click(move |_, _, cx| {
                                        ctrl_del.delete_conversation_with_undo(&cid_del);
                                        cx.refresh_windows();
                                    })
                                    .child(icon(IconName::Trash, px(11.5), sub_color)),
                            ),
                    )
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
                    .rounded(px(GestuRadius::CONTROL))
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
                            .rounded(px(GestuRadius::SNUG))
                            .bg(argb_to_hsla(palette.primary))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_primary))
                            .on_click(move |_, _, cx| {
                                ctrl_undo.undo_last_delete();
                                cx.refresh_windows();
                            })
                            .child(icon(
                                IconName::Undo2,
                                px(11.0),
                                argb_to_hsla(palette.on_primary),
                            ))
                            .child("Undo"),
                    ),
            )
        })
        // Pinned Settings Footer (+ help `?` button beside Settings)
        .child(
            div()
                .p(px(10.0))
                .border_t_1()
                .border_color(line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(settings_footer_button(
                            active_route == AppRoute::Settings,
                            ctrl_nav_set.update_available().is_some(),
                            palette,
                            move || {
                                *write_recover(&ctrl_nav_set.active_route) =
                                    AppRoute::Settings;
                            },
                        )),
                )
                .child({
                    let on_side = callbacks.on_toggle_side_chat.clone();
                    div()
                        .id("sidebar-side-chat-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .w(px(36.0))
                        .h(px(34.0))
                        .rounded(px(GestuRadius::CONTROL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(move |_, window, cx| on_side(window, cx))
                        .child(icon(IconName::MessageCircle, px(16.0), argb_to_hsla(palette.on_background)))
                })
                .child({
                    let on_help = callbacks.on_open_help.clone();
                    div()
                        .id("sidebar-help-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .w(px(36.0))
                        .h(px(34.0))
                        .rounded(px(GestuRadius::CONTROL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, window, cx| on_help(window, cx))
                        .child("?")
                }),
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

fn workspace_nav_button(
    label: &'static str,
    ic: IconName,
    active: bool,
    palette: &GestuPalette,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let fg = if active {
        argb_to_hsla(palette.on_secondary_container)
    } else {
        argb_to_hsla(palette.on_surface_variant)
    };
    let mut btn = div()
        .id(SharedString::from(format!("nav-{label}")))
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .px(px(GestuSpacing::SM))
        .py(px(GestuSpacing::COMPACT))
        .rounded(px(GestuRadius::SMALL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::COMPACT))
        .text_size(px(GestuTypeScale::BODY))
        .on_click(move |_, _, cx| {
            on_press();
            cx.refresh_windows();
        });

    if active {
        btn = btn
            .bg(argb_to_hsla(palette.secondary_container))
            .border_1()
            .border_color(argb_alpha(palette.secondary, 0.55))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg);
    } else {
        btn = btn
            .bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(hairline(palette))
            .text_color(fg)
            .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)));
    }

    btn.child(icon(ic, px(13.5), fg))
        .child(div().min_w_0().truncate().child(label))
}

fn settings_footer_button(
    active: bool,
    show_badge: bool,
    palette: &GestuPalette,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let fg = if active {
        argb_to_hsla(palette.on_secondary_container)
    } else {
        argb_to_hsla(palette.on_background)
    };
    let mut btn = div()
        .id("nav-Settings")
        .relative()
        .cursor_pointer()
        .w_full()
        .px(px(GestuSpacing::CONTROL))
        .py(px(GestuSpacing::SM))
        .rounded(px(GestuRadius::CONTROL))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(GestuSpacing::SM))
        .on_click(move |_, _, cx| {
            on_press();
            cx.refresh_windows();
        });

    if active {
        btn = btn
            .bg(argb_to_hsla(palette.secondary_container))
            .border_1()
            .border_color(argb_alpha(palette.secondary, 0.55));
    } else {
        btn = btn
            .bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(hairline(palette))
            .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)));
    }

    btn.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(icon(IconName::Settings2, px(15.0), fg))
            .child(
                div()
                    .text_size(px(GestuTypeScale::BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child("Settings"),
            ),
    )
    .child(
        div()
            .font_family("JetBrains Mono")
            .text_size(px(GestuTypeScale::CAPTION))
            .text_color(argb_to_hsla(palette.on_surface_variant))
            .child("Ctrl+,"),
    )
    .when(show_badge, |el| {
        el.child(
            div()
                .absolute()
                .top(px(4.0))
                .right(px(4.0))
                .w(px(6.0))
                .h(px(6.0))
                .rounded(px(3.0))
                .bg(argb_to_hsla(palette.primary)),
        )
    })
}

/// Extracts a 1-line last-message snippet preview and compact mono metadata (`HH:MM · model`).
fn conversation_preview_and_meta(
    conv: &Conversation,
    now_local: DateTime<Local>,
) -> (String, Option<String>) {
    let snippet = conv
        .messages
        .iter()
        .rev()
        .find(|m| !m.role.eq_ignore_ascii_case("tool") && !m.content.trim().is_empty())
        .map(|m| collapse_snippet(&m.content, 64))
        .unwrap_or_else(|| {
            if conv.messages.is_empty() {
                "No messages yet".to_string()
            } else {
                format!("{} messages", conv.messages.len())
            }
        });

    let ts_ms = conv
        .messages
        .last()
        .map(|m| m.timestamp_epoch_ms)
        .filter(|&t| t > 0)
        .unwrap_or(conv.updated_at);

    let time_part = DateTime::from_timestamp_millis(ts_ms).map(|dt| {
        let local: DateTime<Local> = dt.into();
        if local.date_naive() == now_local.date_naive() {
            local.format("%H:%M").to_string()
        } else {
            local.format("%b %d").to_string()
        }
    });

    let model_part = conv
        .messages
        .iter()
        .rev()
        .find_map(|m| m.stat.as_ref().map(|s| s.model_id.trim()))
        .filter(|m| !m.is_empty())
        .map(short_model_label);

    let meta = match (time_part, model_part) {
        (Some(t), Some(m)) => Some(format!("{t} · {m}")),
        (Some(t), None) => Some(t),
        (None, Some(m)) => Some(m),
        (None, None) => None,
    };

    (snippet, meta)
}

fn collapse_snippet(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if out.chars().count() >= max_chars {
            out.push('…');
            break;
        }
        out.push(mapped);
    }
    if out.is_empty() {
        "No messages yet".to_string()
    } else {
        out
    }
}

fn short_model_label(model_id: &str) -> String {
    let trimmed = model_id.trim();
    let lower = trimmed.to_ascii_lowercase();
    let normalized = if lower.ends_with(".gguf")
        || lower.ends_with(".basalt")
        || trimmed.contains('\\')
        || trimmed.contains('/')
        || lower.starts_with(gestu_llm::local_llama::CUSTOM_MODEL_ID_PREFIX)
    {
        crate::model_picker::local_model_display_name(trimmed)
    } else {
        trimmed.to_string()
    };
    if normalized.chars().count() > 28 {
        let truncated: String = normalized.chars().take(27).collect();
        format!("{truncated}…")
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_model_label_normalizes_local_file_paths() {
        assert_eq!(
            short_model_label(r"E:\Models\Ternary-Bonsai-2.5-27B-Q2_0.gguf"),
            "Ternary-Bonsai-2.5-27B-Q2_0"
        );
        assert_eq!(
            short_model_label(r"E:\Models\Inkling-2-Mini-NVFP4-q8.basalt"),
            "Inkling-2-Mini-NVFP4-q8"
        );
        assert_eq!(
            short_model_label(r"E:\Models\Inkling-2-Mini"),
            "Inkling-2-Mini"
        );
        assert_eq!(
            short_model_label("anthropic/claude-sonnet-4"),
            "claude-sonnet-4"
        );
        assert_eq!(short_model_label("gpt-4o-mini"), "gpt-4o-mini");
    }

    #[test]
    fn active_glyph_only_while_turn_runs() {
        assert_eq!(conversation_active_glyph(true), Some("\u{25cf}"));
        assert_eq!(conversation_active_glyph(false), None);
    }

    #[test]
    fn workspace_panels_belong_to_chat() {
        let routes: Vec<AppRoute> = WORKSPACE_ROUTES.iter().map(|(r, _, _)| *r).collect();
        assert_eq!(
            routes,
            vec![
                AppRoute::Chat,
                AppRoute::Ledger,
            ]
        );
    }
}
