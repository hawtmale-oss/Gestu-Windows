//! Ledger screen (S6a): the merged Activity + Stats page. One scroll
//! column — the existing activity renderer, a divider, then the
//! existing stats renderer, both wrapped as-is. Each renderer carries
//! its own page header, so this wrapper adds NO headers of its own
//! (S9 tour fix: doubled "Activity" heading).

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{IntoElement, ParentElement, Styled, div, px};

use crate::state::AppController;
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::ui::activity::render_activity;
use crate::ui::stats::render_stats;
use crate::ui::tokens::GestuSpacing;

pub fn render_ledger(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    expanded_runs: &HashSet<String>,
    on_toggle_run: impl Fn(String) + Clone + 'static,
    cx_app: &gpui_kit::App,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .bg(argb_to_hsla(palette.background))
        .child(
            div()
                .w_full()
                .max_w(px(960.0))
                .mx_auto()
                .px(px(if ctrl.current_geometry().width < 520. {
                    8.
                } else {
                    GestuSpacing::XXL
                }))
                .py(px(GestuSpacing::XXL))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::XL))
                .child(render_activity(ctrl, palette, expanded_runs, on_toggle_run))
                .child(div().w_full().h(px(1.0)).bg(hairline(palette)))
                .child(render_stats(ctrl, palette, cx_app)),
        )
}
