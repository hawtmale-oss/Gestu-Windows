//! Visual 3-group `ThemeTile` gallery mirroring Android's `ThemePicker.kt`.
//!
//! Groups all 17 `ThemeMode` realms into:
//! - **Built-in** (System, Parchment & Gold, Obsidian & Gold, OLED Black, Custom)
//! - **OS-Styled** (Linux Terminal, Ubuntu Yaru, Apple Light, Apple Dark)
//! - **Realms** (8 named Nordic & studio realms)
//!
//! Each tile renders a 64 px live miniature conversation preview using that theme's actual
//! resolved `GestuPalette` (`background` canvas, 2 `primary` advisor bars left, 1 `secondary`
//! seeker bubble right, `tertiary` status dot; split light/dark for `System`), plus name,
//! 1-line caption, and `secondary_container` + `1.5px secondary` selected ring with check badge.

use std::sync::Arc;

use gestu_storage::models::{CanvasBackground, ThemeMode};
use gpui_kit::{
    Div, FontWeight, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, UiNotification};
use crate::theme::{
    DARK_PALETTE, GestuPalette, LIGHT_PALETTE, argb_alpha, argb_to_hsla, palette_for,
};
use crate::ui::tokens::{
    EmbossedVariant, GestuRadius, GestuSpacing, apply_embossed_rest, style_embossed_active,
    style_embossed_hover,
};

use super::components::{card_header, settings_card_with};

struct ThemeTileMeta {
    mode: ThemeMode,
    caption: &'static str,
}

const BUILTIN_THEMES: &[ThemeTileMeta] = &[
    ThemeTileMeta {
        mode: ThemeMode::System,
        caption: "Follows your Windows light or dark mode automatically.",
    },
    ThemeTileMeta {
        mode: ThemeMode::Light,
        caption: "Warm parchment paper with antique brass and frost ink.",
    },
    ThemeTileMeta {
        mode: ThemeMode::Dark,
        caption: "House Obsidian & Gold — deep slate, warm gold and frost.",
    },
    ThemeTileMeta {
        mode: ThemeMode::OledBlack,
        caption: "True #000000 OLED canvas with Obsidian & Gold metals.",
    },
    ThemeTileMeta {
        mode: ThemeMode::Custom,
        caption: "Your own custom primary, secondary, and canvas hex palette.",
    },
];

const OS_STYLED_THEMES: &[ThemeTileMeta] = &[
    ThemeTileMeta {
        mode: ThemeMode::LinuxTerminal,
        caption: "Phosphor green and shell amber on deep TTY charcoal.",
    },
    ThemeTileMeta {
        mode: ThemeMode::LinuxUbuntu,
        caption: "Ubuntu orange and canonical aubergine on dark slate.",
    },
    ThemeTileMeta {
        mode: ThemeMode::AppleLight,
        caption: "Cupertino frosted silver with crisp system blue.",
    },
    ThemeTileMeta {
        mode: ThemeMode::AppleDark,
        caption: "Space gray midnight with vibrant system blue and mint.",
    },
];

const REALM_THEMES: &[ThemeTileMeta] = &[
    ThemeTileMeta {
        mode: ThemeMode::FrostIron,
        caption: "Rime on blue steel. Cold, bright, high contrast.",
    },
    ThemeTileMeta {
        mode: ThemeMode::EmberAsh,
        caption: "Molten volcanic orange and coral cinder on smoked charcoal.",
    },
    ThemeTileMeta {
        mode: ThemeMode::SeidrViolet,
        caption: "Electric orchid violet paired with celestial ice cyan.",
    },
    ThemeTileMeta {
        mode: ThemeMode::TideSalt,
        caption: "Bioluminescent emerald teal and sunlit sand on deep water.",
    },
    ThemeTileMeta {
        mode: ThemeMode::BloodBronze,
        caption: "Ruby crimson velvet and burnished antique gold.",
    },
    ThemeTileMeta {
        mode: ThemeMode::BirchSage,
        caption: "Nordic pine and warm terracotta bark on daylight sage.",
    },
    ThemeTileMeta {
        mode: ThemeMode::LinenCobalt,
        caption: "Royal cobalt ink and warm ochre on gallery linen.",
    },
    ThemeTileMeta {
        mode: ThemeMode::LanternSlate,
        caption: "Champagne lantern light on true carbon graphite.",
    },
];

pub fn render_theme_gallery(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    highlighted: super::components::CardTarget,
) -> Div {
    let cur_theme = ctrl.settings.theme_mode();
    let custom_p = ctrl.settings.custom_theme_primary_hex();
    let custom_s = ctrl.settings.custom_theme_secondary_hex();
    let custom_b = ctrl.settings.custom_theme_background_hex();

    settings_card_with(palette, highlighted, |card| {
        card.child(card_header(
            IconName::SunMoon,
            "Theme Gallery (17 Realms)",
            Some("Preview a realm before switching"),
            palette,
        ))
        .child(theme_group_section(
            "Built-in",
            BUILTIN_THEMES,
            cur_theme,
            ctrl,
            palette,
            &custom_p,
            &custom_s,
            &custom_b,
        ))
        .child(theme_group_section(
            "OS-Styled",
            OS_STYLED_THEMES,
            cur_theme,
            ctrl,
            palette,
            &custom_p,
            &custom_s,
            &custom_b,
        ))
        .child(theme_group_section(
            "Realms",
            REALM_THEMES,
            cur_theme,
            ctrl,
            palette,
            &custom_p,
            &custom_s,
            &custom_b,
        ))
    })
}

#[allow(clippy::too_many_arguments)]
fn theme_group_section(
    group_label: &str,
    items: &[ThemeTileMeta],
    selected: ThemeMode,
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    custom_p: &str,
    custom_s: &str,
    custom_b: &str,
) -> Div {
    const COLUMNS: usize = 4;
    let mut grid = div().w_full().flex().flex_col().gap(px(10.0));
    for chunk in items.chunks(COLUMNS) {
        let mut row = div().w_full().flex().flex_row().gap(px(10.0));
        for item in chunk {
            row = row.child(render_theme_tile(
                item,
                item.mode == selected,
                ctrl,
                palette,
                custom_p,
                custom_s,
                custom_b,
            ));
        }
        for _ in chunk.len()..COLUMNS {
            row = row.child(div().flex_1().min_w_0());
        }
        grid = grid.child(row);
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::SM))
        .pt(px(GestuSpacing::XS))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(group_label.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .h(px(1.0))
                        .bg(argb_alpha(palette.outline_variant, 0.55)),
                ),
        )
        .child(grid)
}

fn render_theme_tile(
    item: &ThemeTileMeta,
    is_selected: bool,
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    custom_p: &str,
    custom_s: &str,
    custom_b: &str,
) -> impl gpui_kit::IntoElement {
    let mode = item.mode;
    let sample = palette_for(
        mode,
        CanvasBackground::ThemeDefault,
        "",
        custom_p,
        custom_s,
        custom_b,
        palette.dark,
    );
    let c_t = ctrl.clone();

    let pal = *palette;
    let mut tile = div()
        .id(SharedString::from(format!("theme-tile-{}", mode.as_name())))
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .p(px(9.0))
        .rounded(px(14.0))
        .flex()
        .flex_col()
        .gap(px(7.0))
        .on_click(move |_, _, cx| {
            c_t.settings.set_theme_mode(mode);
            let _ = c_t.ui_tx.send(UiNotification::ThemeChanged);
            cx.refresh_windows();
        });

    if is_selected {
        tile = apply_embossed_rest(tile, EmbossedVariant::Tonal, palette, false)
            .border_2()
            .border_color(argb_to_hsla(palette.secondary))
            .hover(move |s| {
                style_embossed_hover(s, EmbossedVariant::Tonal, &pal)
                    .border_color(argb_to_hsla(pal.primary))
            })
            .active(move |s| style_embossed_active(s, EmbossedVariant::Tonal, &pal));
    } else {
        tile = apply_embossed_rest(tile, EmbossedVariant::Neutral, palette, false)
            .hover(move |s| {
                style_embossed_hover(s, EmbossedVariant::Neutral, &pal)
                    .border_color(argb_alpha(pal.secondary, 0.58))
            })
            .active(move |s| style_embossed_active(s, EmbossedVariant::Neutral, &pal));
    }

    tile.child(render_theme_miniature(mode, &sample, palette))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_selected {
                            argb_to_hsla(palette.on_secondary_container)
                        } else {
                            argb_to_hsla(palette.on_background)
                        })
                        .child(mode.display_name()),
                )
                .when(is_selected, |el| {
                    el.child(icon(
                        IconName::CircleCheck,
                        px(15.0),
                        argb_to_hsla(palette.secondary),
                    ))
                }),
        )
        .child(
            div()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(if is_selected {
                    argb_alpha(palette.on_secondary_container, 0.80)
                } else {
                    argb_to_hsla(palette.on_surface_variant)
                })
                .child(item.caption),
        )
}

/// 64 px live miniature conversation preview using the theme's resolved `GestuPalette`:
/// - `System`: split Light (left) / Dark (right) halves
/// - All others: theme `background`, 2 `primary` advisor bars left, 1 `secondary_container`/`secondary`
///   seeker bubble right, and a `tertiary` status dot top-right.
fn render_theme_miniature(
    mode: ThemeMode,
    sample: &GestuPalette,
    host_palette: &GestuPalette,
) -> Div {
    let frame_border = argb_alpha(host_palette.on_background, 0.14);

    if mode == ThemeMode::System {
        return div()
            .w_full()
            .h(px(64.0))
            .rounded(px(GestuRadius::CONTROL))
            .overflow_hidden()
            .border_1()
            .border_color(frame_border)
            .flex()
            .flex_row()
            .child(mini_half(&LIGHT_PALETTE))
            .child(div().w(px(1.0)).h_full().bg(frame_border))
            .child(mini_half(&DARK_PALETTE));
    }

    div()
        .w_full()
        .h(px(64.0))
        .rounded(px(GestuRadius::CONTROL))
        .overflow_hidden()
        .border_1()
        .border_color(frame_border)
        .bg(argb_to_hsla(sample.background))
        .px(px(10.0))
        .py(px(9.0))
        .flex()
        .flex_col()
        .justify_between()
        // Top row: advisor bars left + tertiary status dot right
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.5))
                        .child(
                            div()
                                .w(px(88.0))
                                .h(px(8.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(sample.primary)),
                        )
                        .child(
                            div()
                                .w(px(56.0))
                                .h(px(6.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_alpha(sample.primary, 0.45)),
                        ),
                )
                .child(
                    div()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(sample.tertiary)),
                ),
        )
        // Bottom row: seeker bubble right (secondary_container + secondary border)
        .child(
            div().w_full().flex().flex_row().justify_end().child(
                div()
                    .w(px(64.0))
                    .h(px(10.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(sample.secondary_container))
                    .border_1()
                    .border_color(argb_to_hsla(sample.secondary)),
            ),
        )
}

fn mini_half(p: &GestuPalette) -> Div {
    div()
        .flex_1()
        .h_full()
        .bg(argb_to_hsla(p.background))
        .px(px(7.0))
        .py(px(9.0))
        .flex()
        .flex_col()
        .justify_between()
        .child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w(px(38.0))
                                .h(px(7.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(p.primary)),
                        )
                        .child(
                            div()
                                .w(px(24.0))
                                .h(px(5.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_alpha(p.primary, 0.45)),
                        ),
                )
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(p.tertiary)),
                ),
        )
        .child(
            div().w_full().flex().flex_row().justify_end().child(
                div()
                    .w(px(30.0))
                    .h(px(9.0))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(p.secondary_container))
                    .border_1()
                    .border_color(argb_to_hsla(p.secondary)),
            ),
        )
}
