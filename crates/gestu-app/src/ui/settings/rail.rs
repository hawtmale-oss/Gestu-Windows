//! Collapsible `CategoryRail` (`240px` expanded / `68px` collapsed) with Frost selected state,
//! Lucide icons, SemiBold titles, 1-line subtitles, and cross-category search input.

use std::sync::Arc;
use crate::turn_runtime::{read_recover, write_recover};

use gpui_kit::Focusable;
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, SettingsSection};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, GestuSpacing};

use super::SettingsInputs;

pub const RAIL_EXPANDED_WIDTH: f32 = 240.0;
pub const RAIL_COLLAPSED_WIDTH: f32 = 68.0;

#[derive(Debug, Clone, Copy)]
pub struct SectionMeta {
    pub label: &'static str,
    pub subtitle: &'static str,
    pub page_subtitle: &'static str,
    pub icon: IconName,
}

pub fn section_meta(section: SettingsSection) -> SectionMeta {
    match section {
        SettingsSection::General => SectionMeta {
            label: "General",
            subtitle: "Folders, privacy, startup & backup",
            page_subtitle: "Folders, privacy & display",
            icon: IconName::Settings,
        },
        SettingsSection::Theme => SectionMeta {
            label: "Theme & Canvas",
            subtitle: "17 realms, scale, custom hex",
            page_subtitle: "Realms, scale & custom colors",
            icon: IconName::Palette,
        },
        SettingsSection::Services => SectionMeta {
            label: "Services",
            subtitle: "API keys, providers & cloud plans",
            page_subtitle: "Cloud plans, API keys and external providers",
            icon: IconName::Cloud,
        },
        SettingsSection::LocalAi => SectionMeta {
            label: "Local AI",
            subtitle: "Local models & engine tuning",
            page_subtitle: "On-device models and supporting engine settings",
            icon: IconName::Cpu,
        },
        SettingsSection::Agent => SectionMeta {
            label: "Agent, Soul & Memory",
            subtitle: "Soul, memories, heartbeat & tasks",
            page_subtitle: "Persona, memory & heartbeat",
            icon: IconName::Brain,
        },
        SettingsSection::Voice => SectionMeta {
            label: "Voice & Audio",
            subtitle: "Voice chat, Jenny & dictation",
            page_subtitle: "Hands-free chat and dictation",
            icon: IconName::Volume2,
        },
        SettingsSection::Tools => SectionMeta {
            label: "Tools & Permissions",
            subtitle: "Admin elevation, gates & switches",
            page_subtitle: "Permissions & safety gates",
            icon: IconName::Shield,
        },
        SettingsSection::Integrations => SectionMeta {
            label: "Integrations",
            subtitle: "Email IMAP/SMTP & MCP servers",
            page_subtitle: "Email & MCP servers",
            icon: IconName::Server,
        },
        SettingsSection::Skills => SectionMeta {
            label: "Skills",
            subtitle: "Installed SKILL.md workflows",
            page_subtitle: "SKILL.md workflows",
            icon: IconName::WandSparkles,
        },
        SettingsSection::Developer => SectionMeta {
            label: "Developer & Diagnostics",
            subtitle: "Telemetry, updates, logs & setup",
            page_subtitle: "Usage, updates & logs",
            icon: IconName::Terminal,
        },
    }
}

pub fn render_category_rail(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    active_section: SettingsSection,
    searching: bool,
    force_collapsed: bool,
) -> Div {
    let collapsed = force_collapsed || *read_recover(&inputs.rail_collapsed);
    let line = hairline(palette);
    let width = if collapsed {
        RAIL_COLLAPSED_WIDTH
    } else {
        RAIL_EXPANDED_WIDTH
    };

    let toggle_slot = inputs.rail_collapsed.clone();
    let focus_search = inputs.search.clone();

    div()
        .w(px(width))
        .flex_shrink_0()
        .h_full()
        .px(px(if collapsed { 8.0 } else { 12.0 }))
        .py(px(14.0))
        .border_r_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Header: "Categories" + collapse chevron toggle
        .child(
            div()
                .w_full()
                .px(px(if collapsed { 0.0 } else { 4.0 }))
                .flex()
                .flex_row()
                .items_center()
                .when(!collapsed, |el| {
                    el.justify_between().child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(
                                IconName::SlidersHorizontal,
                                px(15.0),
                                argb_to_hsla(palette.primary),
                            ))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child("Categories"),
                            ),
                    )
                })
                .when(collapsed, |el| el.justify_center())
                .child(
                    div()
                        .id("settings-rail-collapse-toggle")
                        .cursor_pointer()
                        .w(px(30.0))
                        .h(px(30.0))
                        .rounded(px(GestuRadius::SMALL))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(move |_, _, cx| {
                            let mut g = write_recover(&toggle_slot);
                            *g = !*g;
                            drop(g);
                            cx.refresh_windows();
                        })
                        .child(icon(
                            if collapsed {
                                IconName::ChevronsRight
                            } else {
                                IconName::ChevronsLeft
                            },
                            px(15.0),
                            argb_to_hsla(palette.on_surface_variant),
                        )),
                ),
        )
        // Search input at top of rail (or compact search button when collapsed)
        .child(if collapsed {
            div()
                .id("settings-rail-collapsed-search")
                .cursor_pointer()
                .w_full()
                .h(px(38.0))
                .rounded(px(GestuRadius::CONTROL))
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(if searching {
                    argb_alpha(palette.secondary, 0.55)
                } else {
                    line
                })
                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                .flex()
                .items_center()
                .justify_center()
                .aria_label("Search settings")
                .on_click(move |_, window, cx| {
                    focus_search.read(cx).focus_handle(cx).focus(window, cx);
                    cx.refresh_windows();
                })
                .child(icon(
                    IconName::Search,
                    px(16.0),
                    argb_to_hsla(if searching {
                        palette.secondary
                    } else {
                        palette.on_surface_variant
                    }),
                ))
                .into_any_element()
        } else {
            div()
                .w_full()
                .rounded(px(GestuRadius::CONTROL))
                .bg(argb_to_hsla(palette.surface_container))
                .border_1()
                .border_color(if searching {
                    argb_alpha(palette.secondary, 0.55)
                } else {
                    line
                })
                .px(px(8.0))
                .py(px(2.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icon(
                    IconName::Search,
                    px(14.0),
                    argb_to_hsla(if searching {
                        palette.secondary
                    } else {
                        palette.on_surface_variant
                    }),
                ))
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&inputs.search)
                            .appearance(false)
                            .bordered(false)
                            .cleanable(true),
                    ),
                )
                .into_any_element()
        })
        // Category rows (Frost selected state!)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(SettingsSection::ALL.iter().copied().map(|(sec, _)| {
                    let meta = section_meta(sec);
                    let is_selected = !searching && active_section == sec;
                    let c = ctrl.clone();
                    let search_clear = inputs.search.clone();
                    let hl_clear = inputs.highlighted_card.clone();
                    let session = inputs.search_session.clone();

                    let icon_color = if is_selected {
                        argb_to_hsla(palette.on_secondary_container)
                    } else {
                        argb_to_hsla(palette.on_surface_variant)
                    };

                    let mut row = div()
                        .id(SharedString::from(format!("rail-sec-{}", meta.label)))
                        .cursor_pointer()
                        .w_full()
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .flex()
                        .flex_row()
                        .items_center()
                        .on_click(move |_, window, cx| {
                            *write_recover(&c.active_settings_section) = sec;
                            if !search_clear.read(cx).value().is_empty() {
                                search_clear.update(cx, |s, c| s.set_value("", window, c));
                            }
                            *hl_clear.borrow_mut() = None;
                            *write_recover(&session) = Default::default();
                            cx.refresh_windows();
                        });

                    if collapsed {
                        row = row.h(px(42.0)).justify_center().px(px(0.0));
                    } else {
                        row = row
                            .px(px(10.0))
                            .py(px(8.0))
                            .gap(px(10.0));
                    }

                    if is_selected {
                        // Frost selected state: secondary_container + 1px secondary@55% + on_secondary_container
                        row = row
                            .bg(argb_to_hsla(palette.secondary_container))
                            .border_color(argb_alpha(palette.secondary, 0.55));
                    } else {
                        row = row
                            .border_color(argb_alpha(palette.outline_variant, 0.0))
                            .hover(|s| {
                                s.bg(argb_alpha(
                                    palette.on_background,
                                    if palette.dark { 0.05 } else { 0.04 },
                                ))
                            });
                    }

                    row.child(
                        div()
                            .w(px(28.0))
                            .h(px(28.0))
                            .flex_shrink_0()
                            .rounded(px(GestuRadius::SMALL))
                            .bg(if is_selected {
                                argb_alpha(palette.secondary, 0.18)
                            } else {
                                argb_alpha(palette.on_background, 0.04)
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(meta.icon, px(15.0), icon_color)),
                    )
                    .when(!collapsed, |el| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_selected {
                                            argb_to_hsla(palette.on_secondary_container)
                                        } else {
                                            argb_to_hsla(palette.on_background)
                                        })
                                        .child(meta.label),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(if is_selected {
                                            argb_alpha(palette.on_secondary_container, 0.78)
                                        } else {
                                            argb_to_hsla(palette.on_surface_variant)
                                        })
                                        .child(meta.subtitle),
                                ),
                        )
                    })
                })),
        )
        // Subtle rail footer
        .when(!collapsed, |el| {
            el.child(
                div()
                    .w_full()
                    .pt(px(GestuSpacing::SM))
                    .border_t_1()
                    .border_color(line)
                    .px(px(4.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(format!("{} categories", SettingsSection::ALL.len())),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_family("JetBrains Mono")
                            .text_color(argb_alpha(palette.on_surface_variant, 0.75))
                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
        })
}
