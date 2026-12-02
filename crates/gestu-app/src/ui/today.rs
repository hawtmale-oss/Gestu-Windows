//! Today Panel — Personal Focus, Upcoming tasks/commitments, and Everyday Drafts.
//!
//! Wave 1 scaffold stub; Wave 2 replaces the body with full `DailyFocusStore` & Today UI.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui_kit::{
    FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    div, px,
};

use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuRadius, GestuSpacing, accent_rule, card_plate, page_header, row_icon_tile,
};

pub fn render_today(
    _ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    _cx_app: &gpui_kit::App,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(argb_to_hsla(palette.background))
        .p(px(GestuSpacing::XXXL))
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .w_full()
                .max_w(px(640.0))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::XL))
                .child(page_header(
                    "Today",
                    "Personal focus, upcoming runs & everyday drafts",
                    palette,
                ))
                .child(
                    card_plate(palette)
                        .p(px(GestuSpacing::XL))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::MD))
                        .child(row_icon_tile(palette, IconName::CalendarDays))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(GestuSpacing::XS))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Today Workspace"),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child("Track daily focus items, review upcoming automations and commitments, or pick an everyday draft."),
                                ),
                        ),
                ),
        )
}

pub fn render_today_drawer(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    _cx_app: &gpui_kit::App,
) -> impl IntoElement {
    let ctrl_close = ctrl.clone();
    let line = hairline(palette);
    div()
        .w(px(360.0))
        .flex_shrink_0()
        .h_full()
        .bg(argb_to_hsla(palette.surface_container_low))
        .border_l_1()
        .border_color(line)
        .p(px(GestuSpacing::LG))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::MD))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(GestuSpacing::XS))
                        .child(
                            div()
                                .font_family("Cinzel")
                                .text_size(px(20.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child("Today"),
                        )
                        .child(accent_rule(palette, 44.0)),
                )
                .child(
                    div()
                        .id("today-drawer-close")
                        .cursor_pointer()
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded(px(GestuRadius::SMALL))
                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(move |_, _, app| {
                            ctrl_close.today_drawer_open.store(false, Ordering::SeqCst);
                            app.refresh_windows();
                        })
                        .child(icon(
                            IconName::X,
                            px(15.0),
                            argb_to_hsla(palette.on_surface_variant),
                        )),
                ),
        )
        .child(
            card_plate(palette)
                .p(px(GestuSpacing::LG))
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("Today focus drawer (Ctrl+Shift+T to toggle)."),
        )
}
