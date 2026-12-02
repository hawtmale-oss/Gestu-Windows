//! Shared Settings UI building blocks built on [`crate::ui::tokens`].
//!
//! Enforces Gestu's two-tone visual grammar:
//! - Gold (`primary`) for advisor accents, enabled switches, primary CTAs, and active highlight rings.
//! - Frost (`secondary` / `secondary_container`) for selected rail rows, active filter/option chips,
//!   and chosen theme tiles.

use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::{
    App, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuRadius, GestuSemantics, GestuSpacing, card_plate, pill_switch, row_icon_tile,
};

/// Convenience wrapper returning a 16 px Settings card built on [`tokens::card_plate`] with a
/// subtle top accent sheen and an optional `1.5 px` primary highlight ring when jumped to from search.
pub fn settings_card_with(
    palette: &GestuPalette,
    highlighted: bool,
    build: impl FnOnce(Div) -> Div,
) -> Div {
    let mut card = card_plate(palette)
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col();

    if highlighted {
        card = card
            .border_2()
            .border_color(argb_to_hsla(palette.primary))
            .bg(argb_alpha(
                palette.primary,
                if palette.dark { 0.08 } else { 0.06 },
            ));
    }

    let body = build(
        div()
            .w_full()
            .min_w_0()
            .p(px(18.0))
            .flex()
            .flex_col()
            .gap(px(12.0)),
    );

    card.child(
        div()
            .w_full()
            .h(px(1.0))
            .bg(argb_alpha(palette.primary, if highlighted { 0.55 } else { 0.14 })),
    )
    .child(body)
}

/// Card header with a 36×36 px [`tokens::row_icon_tile`], SemiBold title, and optional muted subtitle.
pub fn card_header(
    icon_name: IconName,
    title: &str,
    subtitle: Option<&str>,
    palette: &GestuPalette,
) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(GestuSpacing::MD))
        .child(row_icon_tile(palette, icon_name))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title.to_string()),
                )
                .when_some(subtitle.map(str::to_string), |el, sub| {
                    el.child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(sub),
                    )
                }),
        )
}

/// Android-parity `ToggleableHeadline` row: optional icon tile + title & description on the left,
/// real 50×30 px [`tokens::pill_switch`] on the right.
pub fn toggle_row(
    id: impl Into<SharedString>,
    icon_name: Option<IconName>,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    checked: bool,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    let desc: SharedString = description.into();
    div()
        .w_full()
        .min_w_0()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(GestuRadius::CHIP))
        .border_1()
        .border_color(if checked {
            argb_alpha(palette.primary, 0.24)
        } else {
            hairline(palette)
        })
        .bg(argb_to_hsla(palette.surface_container))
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
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .when_some(icon_name, |el, ic| el.child(row_icon_tile(palette, ic)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(title.into()),
                        )
                        .when(!desc.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(12.0))
                                    .line_height(px(17.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(desc),
                            )
                        }),
                ),
        )
        .child(pill_switch(id.into(), checked, palette, on_toggle))
}

/// Compact toggle row for dense lists (per-tool switches, etc.) using a real [`tokens::pill_switch`].
pub fn toggle_row_compact(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    subtitle: Option<&str>,
    checked: bool,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex_1()
        .min_w(px(250.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(GestuRadius::CONTROL))
        .border_1()
        .border_color(if checked {
            argb_alpha(palette.primary, 0.22)
        } else {
            hairline(palette)
        })
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.5))
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .font_family("JetBrains Mono")
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title.into()),
                )
                .when_some(subtitle.map(str::to_string), |el, sub| {
                    el.child(
                        div()
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(sub),
                    )
                }),
        )
        .child(pill_switch(id.into(), checked, palette, on_toggle))
}

/// Selection chip (for multi-choice options like UI scale, context window, KV quant, voice presets).
/// Uses Frost (`secondary_container` + `secondary@55%`) for selected options.
pub fn chip_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let mut chip = div()
        .id(id.into())
        .cursor_pointer()
        .px(px(11.0))
        .py(px(6.0))
        .rounded(px(GestuRadius::CONTROL))
        .border_1()
        .text_size(px(12.5))
        .on_click(move |_, win, cx| {
            on_click(win, cx);
        });

    if active {
        chip = chip
            .bg(argb_to_hsla(palette.secondary_container))
            .border_color(argb_alpha(palette.secondary, 0.55))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(argb_to_hsla(palette.on_secondary_container));
    } else {
        chip = chip
            .bg(argb_to_hsla(palette.surface_container))
            .border_color(hairline(palette))
            .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
            .text_color(argb_to_hsla(palette.on_background));
    }

    chip.child(label.into())
}

/// Action button pill (Primary gold CTA, subtle surface secondary, or danger container).
pub fn action_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    danger: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    action_pill_icon(id, None, label, primary, danger, palette, on_click)
}

/// Action button pill with an optional leading Lucide icon.
pub fn action_pill_icon(
    id: impl Into<SharedString>,
    leading_icon: Option<IconName>,
    label: impl Into<SharedString>,
    primary: bool,
    danger: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (bg, fg, border_c) = if danger {
        (
            argb_to_hsla(palette.error_container),
            argb_to_hsla(palette.on_error_container),
            argb_alpha(palette.error, 0.35),
        )
    } else if primary {
        (
            argb_to_hsla(palette.primary),
            argb_to_hsla(palette.on_primary),
            argb_to_hsla(palette.primary),
        )
    } else {
        (
            argb_to_hsla(palette.surface_container_high),
            argb_to_hsla(palette.on_background),
            hairline(palette),
        )
    };

    div()
        .id(id.into())
        .cursor_pointer()
        .px(px(13.0))
        .py(px(7.0))
        .rounded(px(GestuRadius::CONTROL))
        .border_1()
        .border_color(border_c)
        .bg(bg)
        .hover(|s| s.opacity(0.90))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(12.5))
        .font_weight(if primary {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(fg)
        .on_click(move |_, win, cx| {
            on_click(win, cx);
        })
        .when_some(leading_icon, |el, ic| el.child(icon(ic, px(14.0), fg)))
        .child(label.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Ok,
    Warn,
    Info,
    Error,
    Primary,
    Secondary,
    Neutral,
}

/// Compact semantic status / format badge.
pub fn status_badge(
    label: impl Into<SharedString>,
    leading_icon: Option<IconName>,
    tone: BadgeTone,
    palette: &GestuPalette,
) -> Div {
    let sem = GestuSemantics::for_palette(palette);
    let (bg, fg, border) = match tone {
        BadgeTone::Ok => (
            argb_to_hsla(sem.status_ok_container),
            argb_to_hsla(sem.status_ok),
            argb_alpha(sem.status_ok, 0.40),
        ),
        BadgeTone::Warn => (
            argb_to_hsla(sem.status_warn_container),
            argb_to_hsla(sem.on_status_warn_container),
            argb_alpha(sem.status_warn, 0.40),
        ),
        BadgeTone::Info => (
            argb_to_hsla(sem.status_info_container),
            argb_to_hsla(sem.on_status_info_container),
            argb_alpha(sem.status_info, 0.40),
        ),
        BadgeTone::Error => (
            argb_to_hsla(palette.error_container),
            argb_to_hsla(palette.on_error_container),
            argb_alpha(palette.error, 0.40),
        ),
        BadgeTone::Primary => (
            argb_to_hsla(palette.primary_container),
            argb_to_hsla(palette.on_primary_container),
            argb_alpha(palette.primary, 0.38),
        ),
        BadgeTone::Secondary => (
            argb_to_hsla(palette.secondary_container),
            argb_to_hsla(palette.on_secondary_container),
            argb_alpha(palette.secondary, 0.45),
        ),
        BadgeTone::Neutral => (
            argb_to_hsla(palette.surface_container_high),
            argb_to_hsla(palette.on_surface_variant),
            hairline(palette),
        ),
    };

    div()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(GestuRadius::SNUG))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .when_some(leading_icon, |el, ic| el.child(icon(ic, px(12.5), fg)))
        .child(label.into())
}

pub fn themed_input_box(palette: &GestuPalette, input: Input) -> Div {
    div()
        .w_full()
        .min_w_0()
        .rounded(px(GestuRadius::CONTROL))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .px(px(8.0))
        .py(px(2.0))
        .child(input.appearance(false).bordered(false))
}

pub fn themed_textarea_box(palette: &GestuPalette, area: Textarea) -> Div {
    div()
        .w_full()
        .min_w_0()
        .rounded(px(GestuRadius::CONTROL))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .p(px(8.0))
        .child(area.appearance(false).bordered(false))
}

pub fn field_label(text: &str, palette: &GestuPalette) -> Div {
    div()
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(argb_to_hsla(palette.on_surface_variant))
        .child(text.to_string())
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn open_external_url(url: &str) {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || (!trimmed.starts_with("https://") && !trimmed.starts_with("http://"))
    {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}
