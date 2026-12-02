//! Usage & Telemetry screen — Token volume, cache savings, cost, speed & model breakdown.
//!
//! Wave 1 scaffold stub; Wave 2 replaces the body with the full Stats dashboard.

use std::sync::Arc;

use gpui_kit::{FontWeight, IntoElement, ParentElement, Styled, div, px};

use crate::icons::IconName;
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_to_hsla};
use crate::ui::tokens::{GestuSpacing, card_plate, page_header, row_icon_tile};

pub fn render_stats(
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
                .max_w(px(900.0))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::XL))
                .child(page_header(
                    "Usage & Telemetry",
                    "Token volume, cache savings, estimated cost & per-model speed",
                    palette,
                ))
                .child(
                    card_plate(palette)
                        .p(px(GestuSpacing::XL))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::MD))
                        .child(row_icon_tile(palette, IconName::ChartColumn))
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
                                        .child("Usage Analytics"),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child("Inspect daily, weekly, monthly, and yearly token usage and model performance."),
                                ),
                        ),
                ),
        )
}
