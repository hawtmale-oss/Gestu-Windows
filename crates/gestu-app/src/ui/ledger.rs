//! Ledger screen (S6a): the merged Activity + Stats page. One scroll
//! column — "Activity" section (the existing activity renderer, wrapped
//! as-is), a divider, then the "Usage" section (the existing stats
//! renderer, wrapped as-is). The only new strings here are the two
//! section headers.

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{FontWeight, IntoElement, ParentElement, Styled, div, px};

use crate::state::AppController;
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::ui::activity::render_activity;
use crate::ui::stats::render_stats;
use crate::ui::tokens::GestuSpacing;

fn section_header(label: &'static str, palette: &GestuPalette) -> impl IntoElement {
    div()
        .text_size(px(18.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(argb_to_hsla(palette.on_background))
        .child(label)
}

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
                .px(px(GestuSpacing::XXL))
                .py(px(GestuSpacing::XXL))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::XL))
                .child(section_header("Activity", palette))
                .child(render_activity(ctrl, palette, expanded_runs, on_toggle_run))
                .child(div().w_full().h(px(1.0)).bg(hairline(palette)))
                .child(section_header("Usage", palette))
                .child(render_stats(ctrl, palette, cx_app)),
        )
}
