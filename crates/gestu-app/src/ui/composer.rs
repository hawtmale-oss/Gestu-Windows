//! The composer's controls: the model chip and its picker, the thinking chip and its picker, the
//! local engine readout, and the icon buttons on the composer's toolbar.
//!
//! Both pickers open cleanly above the composer (clearing the textarea) or below the header pill,
//! and close on a click anywhere else; the shell draws the click-away layer while one is open.

use crate::turn_runtime::{read_recover, write_recover};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui_kit::assets::IconName;
use gpui_kit::{
    Anchor, AnyElement, BoxShadow, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, anchored, deferred, div, linear_color_stop,
    linear_gradient, point, prelude::FluentBuilder as _, px,
};

use crate::icons::icon;
use crate::model_picker::{
    LocalEngineBadge, ModelChoice, ModelChoiceKind, thinking_hint, thinking_label,
};
use crate::state::{AppController, AppRoute, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, darken_argb, hairline, lighten_argb};
use crate::ui::harness::{HarnessSandboxMode, HarnessWorkspaceState};
use crate::ui::tokens::{
    EmbossedVariant, GestuRadius, GestuSemantics, GestuSpacing, card_plate, embossed_foreground,
    style_embossed_surface,
};
use gestu_llm::stream::ThinkingDepth;
use gestu_storage::models::ThemeMode;

/// Which composer or toolbar popover is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerMenu {
    /// The model picker, opened from the composer chip (opens upward above the composer).
    Model,
    /// The model picker, opened from the header pill (opens downward).
    HeaderModel,
    /// The thinking-level picker (opens upward above the composer).
    Thinking,
    /// Chat header `⋯` dot menu (overflow & quick options: Memory creation, Turbo, Today, Theme, Dry-Run, Settings).
    HeaderOverflow,
    Navigation,
    ReplyActions(usize),
    /// Composer action-row `⋯` dot menu (collapsed Thinking, Memory creation, Turbo, Local Engine).
    ComposerOverflow,
    /// Settings top-bar `⋯` dot menu (collapsed Today / Studio / Ledger navigation links).
    SettingsOverflow,
    /// Harness top-bar `⋯` dot menu (collapsed Sandbox / Plan / Follow / Split / Inspector).
    HarnessOverflow,
}

impl AppController {
    pub fn composer_menu(&self) -> Option<ComposerMenu> {
        *read_recover(&self.composer_menu)
    }

    pub fn set_composer_menu(&self, menu: Option<ComposerMenu>) {
        *write_recover(&self.composer_menu) = menu;
    }

    fn toggle_composer_menu(&self, menu: ComposerMenu) {
        let next = if self.composer_menu() == Some(menu) {
            None
        } else {
            Some(menu)
        };
        self.set_composer_menu(next);
    }
}

/// A round, tactile embossed icon key for the composer toolbar.
pub fn icon_button(
    id: impl Into<SharedString>,
    name: IconName,
    palette: &GestuPalette,
    active: bool,
    on_click: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let variant = if active {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Ghost
    };
    let fg = embossed_foreground(variant, palette, false);
    let base = div()
        .id(id.into())
        .flex_shrink_0()
        .w(px(34.0))
        .h(px(34.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .items_center()
        .justify_center()
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(icon(name, px(16.5), fg));
    style_embossed_surface(base, variant, palette, false)
}

/// An embossed hardware pill chip: leading icon, label, trailing chevron.
fn chip(
    id: &'static str,
    lead: IconName,
    label: String,
    palette: &GestuPalette,
    open: bool,
    max_label_w: f32,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let variant = if open {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Neutral
    };
    let base = div()
        .id(id)
        .flex_shrink_1()
        .min_w_0()
        .h(px(32.0))
        .pl(px(10.0))
        .pr(px(8.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(icon(
            lead,
            px(14.0),
            argb_to_hsla(if open {
                palette.on_secondary_container
            } else {
                palette.primary
            }),
        ))
        .child(
            div()
                .min_w_0()
                .flex_shrink_1()
                .max_w(px(max_label_w))
                .truncate()
                .whitespace_nowrap()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(argb_to_hsla(if open {
                    palette.on_secondary_container
                } else {
                    palette.on_background
                }))
                .child(label),
        )
        .child(icon(
            if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            },
            px(13.0),
            argb_to_hsla(if open {
                palette.on_secondary_container
            } else {
                palette.on_surface_variant
            }),
        ));
    style_embossed_surface(base, variant, palette, false)
}

/// The floating elevated panel a picker draws into (specular card plate; outer anchor adds `shadow_lg`).
fn popover_panel(palette: &GestuPalette, width: f32) -> gpui_kit::Div {
    card_plate(palette)
        .w(px(width))
        .p(px(GestuSpacing::COMPACT))
        .flex()
        .flex_col()
        .gap(px(2.0))
}

fn section_label(text: &str, palette: &GestuPalette) -> gpui_kit::Div {
    div()
        .px(px(10.0))
        .pt(px(8.0))
        .pb(px(4.0))
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(argb_alpha(palette.on_surface_variant, 0.85))
        .child(text.to_uppercase())
}

fn divider(palette: &GestuPalette) -> gpui_kit::Div {
    div()
        .mx(px(6.0))
        .my(px(4.0))
        .h(px(1.0))
        .bg(hairline(palette))
}

/// One selectable menu row: icon, title, caption, and a check when it is the one in force.
#[allow(clippy::too_many_arguments)]
fn menu_row(
    id: SharedString,
    lead: IconName,
    title: String,
    caption: Option<String>,
    selected: bool,
    trailing_busy: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let title_color = if selected {
        argb_to_hsla(palette.on_secondary_container)
    } else {
        argb_to_hsla(palette.on_background)
    };
    let icon_color = if selected {
        argb_to_hsla(palette.secondary)
    } else {
        argb_to_hsla(palette.on_surface_variant)
    };
    let variant = if selected {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Ghost
    };
    let base = div()
        .id(id)
        .flex_shrink_0()
        .w_full()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(GestuRadius::CONTROL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(icon(lead, px(15.0), icon_color))
        .child(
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
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(title_color)
                        .child(title),
                )
                .when_some(caption, |el, cap| {
                    el.child(
                        div()
                            .w_full()
                            .text_size(px(12.0))
                            .line_height(px(16.0))
                            .text_color(argb_to_hsla(if selected {
                                palette.on_secondary_container
                            } else {
                                palette.on_surface_variant
                            }))
                            .child(cap),
                    )
                }),
        )
        .when(trailing_busy, |el| {
            el.child(icon(
                IconName::LoaderCircle,
                px(14.0),
                argb_to_hsla(palette.primary),
            ))
        })
        .when(selected && !trailing_busy, |el| {
            el.child(icon(
                IconName::Check,
                px(15.0),
                argb_to_hsla(palette.secondary),
            ))
        });
    style_embossed_surface(base, variant, palette, false)
}

fn open_settings_section(ctrl: &Arc<AppController>, section: SettingsSection) {
    ctrl.set_composer_menu(None);
    *write_recover(&ctrl.active_settings_section) = section;
    *write_recover(&ctrl.active_route) = AppRoute::Settings;
}

/// The model picker's contents: cloud instances, local files, and the folder/settings actions.
fn model_menu_body(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let (cloud, local) = ctrl.model_choices();
    let loading = matches!(ctrl.local_engine_badge(), LocalEngineBadge::Loading(_));
    let folders = ctrl.model_folders();

    let mut list = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(2.0));

    let row_for = |choice: ModelChoice, idx: usize| -> AnyElement {
        let c = ctrl.clone();
        let busy = choice.active && loading && matches!(choice.kind, ModelChoiceKind::LocalFile(_));
        let lead = match &choice.kind {
            ModelChoiceKind::Instance(_) => IconName::Cloud,
            ModelChoiceKind::LocalFile(_) => IconName::Cpu,
        };
        let kind = choice.kind.clone();
        menu_row(
            SharedString::from(format!("model-choice-{idx}")),
            lead,
            choice.title,
            Some(choice.subtitle),
            choice.active,
            busy,
            palette,
            move |_, cx| {
                match &kind {
                    ModelChoiceKind::Instance(iid) => c.select_service_instance(iid),
                    ModelChoiceKind::LocalFile(path) => c.select_local_model(path),
                }
                c.set_composer_menu(None);
                cx.refresh_windows();
            },
        )
        .into_any_element()
    };

    let suggestions = ctrl.suggested_model_folders();
    if !local.is_empty() || suggestions.is_empty() {
        list = list.child(section_label("On this PC · Recommended", palette));
    }
    if local.is_empty() && suggestions.is_empty() {
        list = list.child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .text_size(px(12.0))
                .line_height(px(17.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(if folders.is_empty() {
                    "Add a folder of local models to run them in place.".to_string()
                } else {
                    format!("No models found in {}.", folders.join(", "))
                }),
        );
    } else {
        for (i, choice) in local.into_iter().enumerate() {
            list = list.child(row_for(choice, 1000 + i));
        }
    }

    // Folders found to hold .gguf files that are not model folders yet: one click adds them.
    if !suggestions.is_empty() {
        list = list.child(section_label("Found on this PC", palette));
        for (i, (dir, n)) in suggestions.into_iter().enumerate() {
            let c_add = ctrl.clone();
            let dir_add = dir.clone();
            list = list.child(menu_row(
                SharedString::from(format!("model-suggest-{i}")),
                IconName::FolderPlus,
                format!("Add {dir}"),
                Some(format!(
                    "{n} model{} · runs in place, nothing is copied",
                    if n == 1 { "" } else { "s" }
                )),
                false,
                false,
                palette,
                move |_, cx| {
                    c_add.add_model_folder(std::path::Path::new(&dir_add));
                    cx.refresh_windows();
                },
            ));
        }
    }

    if !cloud.is_empty() {
        list = list.child(section_label("Services", palette));
        for (i, choice) in cloud.into_iter().enumerate() {
            list = list.child(row_for(choice, i));
        }
    }
    let c_folder = ctrl.clone();
    let c_local_settings = ctrl.clone();
    let c_settings = ctrl.clone();
    let api = ctrl.clone();
    popover_panel(palette, 360.0)
        .child(list)
        .child(divider(palette))
        .child(menu_row(
            "model-add-folder".into(),
            IconName::FolderPlus,
            "Add model folder…".into(),
            Some(if folders.is_empty() {
                "GGUF, Basalt or SafeTensors".into()
            } else {
                format!("Watching {}", folders.join(", "))
            }),
            false,
            false,
            palette,
            move |_, cx| {
                c_folder.set_composer_menu(None);
                let c = c_folder.clone();
                crate::dialogs::run(
                    cx,
                    || {
                        rfd::FileDialog::new()
                            .set_title("Choose a folder with .gguf models")
                            .pick_folder()
                    },
                    move |dir, _| c.add_model_folder(&dir),
                );
                cx.refresh_windows();
            },
        ))
        .when(!ctrl.settings.total_privacy_mode(), |panel| {
            panel.child(menu_row(
                "model-api".into(),
                IconName::Key,
                "Use my API key…".into(),
                None,
                false,
                false,
                palette,
                move |_, cx| {
                    api.set_composer_menu(None);
                    let _ = api.ui_tx.send(UiNotification::AddApiProvider);
                    cx.refresh_windows();
                },
            ))
        })
        .child(menu_row(
            "model-local-settings".into(),
            IconName::Cpu,
            "Local AI settings…".into(),
            None,
            false,
            false,
            palette,
            move |_, cx| {
                open_settings_section(&c_local_settings, SettingsSection::LocalAi);
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "model-manage".into(),
            IconName::Settings2,
            "Services, Gestu Cloud & plans…".into(),
            None,
            false,
            false,
            palette,
            move |_, cx| {
                open_settings_section(&c_settings, SettingsSection::Services);
                cx.refresh_windows();
            },
        ))
}

/// The thinking picker's contents.
fn thinking_menu_body(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let menu = ctrl.thinking_menu();
    let mut panel = popover_panel(palette, 300.0).child(section_label(
        if menu.is_local {
            "Thinking · local budget"
        } else {
            "Thinking"
        },
        palette,
    ));
    for depth in menu.options {
        let c = ctrl.clone();
        let lead = match depth {
            ThinkingDepth::Off => IconName::Zap,
            ThinkingDepth::Default => IconName::Sparkles,
            ThinkingDepth::Max => IconName::BrainCircuit,
            _ => IconName::Brain,
        };
        panel = panel.child(menu_row(
            SharedString::from(format!("thinking-{}", thinking_label(depth))),
            lead,
            thinking_label(depth).into(),
            Some(thinking_hint(depth, menu.is_local)),
            depth == menu.current,
            false,
            palette,
            move |_, cx| {
                c.set_active_thinking(depth);
                c.set_composer_menu(None);
                cx.refresh_windows();
            },
        ));
    }
    panel
}

/// Wraps a picker body so it floats cleanly above the composer card (never overlapping the
/// textarea) when opened upward, or below the trigger button when opened downward.
fn float_from_chip(ctrl: &AppController, body: gpui_kit::Div, upward: bool) -> AnyElement {
    float_from_chip_aligned(ctrl, body, upward, false)
}

fn float_from_chip_aligned(
    ctrl: &AppController,
    body: gpui_kit::Div,
    upward: bool,
    align_right: bool,
) -> AnyElement {
    let geom = ctrl.current_geometry();
    let max_w = (geom.width - 28.).max(160.);
    let max_h = (geom.height - 74.).clamp(120., 420.);
    let (anchor, offset) = match (upward, align_right) {
        (true, false) => (Anchor::BottomLeft, point(px(0.0), px(-68.0))),
        (true, true) => (Anchor::BottomRight, point(px(32.0), px(-68.0))),
        (false, false) => (Anchor::TopLeft, point(px(0.0), px(38.0))),
        (false, true) => (Anchor::TopRight, point(px(32.0), px(38.0))),
    };
    div()
        .absolute()
        .top_0()
        .left_0()
        .child(
            deferred(
                anchored()
                    .anchor(anchor)
                    .offset(offset)
                    .snap_to_window_with_margin(px(12.0))
                    .child(
                        div()
                            .id("composer-popover")
                            .occlude()
                            .max_w(px(max_w))
                            .max_h(px(max_h))
                            .overflow_y_scroll()
                            .rounded(px(GestuRadius::CARD))
                            .shadow_lg()
                            .child(body.max_w(px(max_w)).flex_shrink_0()),
                    ),
            )
            .with_priority(2),
        )
        .into_any_element()
}

/// Compact `⋯` embossed dot-menu trigger pill with optional glowing status LED dot.
fn dot_menu_trigger(
    id: impl Into<SharedString>,
    open: bool,
    alert_color: Option<u32>,
    palette: &GestuPalette,
    on_click: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let variant = if open {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Neutral
    };
    let icon_fg = argb_to_hsla(if open {
        palette.on_secondary_container
    } else {
        palette.on_surface_variant
    });
    let base = div()
        .id(id.into())
        .flex_shrink_0()
        .h(px(30.0))
        .min_w(px(30.0))
        .px(px(8.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(icon(IconName::Ellipsis, px(15.0), icon_fg))
        .when_some(alert_color, |el, col| {
            el.child(
                div()
                    .w(px(6.5))
                    .h(px(6.5))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(col))
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(0.0), argb_alpha(col, 0.72))
                            .blur_radius(px(5.0)),
                    ]),
            )
        });
    style_embossed_surface(base, variant, palette, false)
}

/// The composer's model chip sized for the active content width.
pub fn model_chip_sized(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    max_label_w: f32,
) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::Model);
    let (_, model) = ctrl.active_provider_label();
    let lead = if ctrl.active_is_local() {
        IconName::Cpu
    } else {
        IconName::Sparkles
    };
    let c = ctrl.clone();
    div()
        .relative()
        .min_w_0()
        .flex_shrink_1()
        .child(
            chip(
                "composer-model-chip",
                lead,
                model,
                palette,
                open,
                max_label_w,
            )
            .on_click(move |_, _, cx| {
                c.toggle_composer_menu(ComposerMenu::Model);
                cx.refresh_windows();
            }),
        )
        .when(open, |el| {
            el.child(float_from_chip(ctrl, model_menu_body(ctrl, palette), true))
        })
        .into_any_element()
}

/// The header's provider/model pill sized for the active content width.
pub fn header_model_pill_sized(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    max_label_w: f32,
) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::HeaderModel);
    let (provider, model) = ctrl.active_provider_label();
    let lead = if ctrl.active_is_local() {
        IconName::Cpu
    } else {
        IconName::Cloud
    };
    let label = if max_label_w < 170.0 {
        model
    } else {
        format!("{provider} · {model}")
    };
    let c = ctrl.clone();
    div()
        .relative()
        .min_w_0()
        .flex_shrink_1()
        .child(
            chip("header-model-pill", lead, label, palette, open, max_label_w).on_click(
                move |_, _, cx| {
                    c.toggle_composer_menu(ComposerMenu::HeaderModel);
                    cx.refresh_windows();
                },
            ),
        )
        .when(open, |el| {
            el.child(float_from_chip(ctrl, model_menu_body(ctrl, palette), false))
        })
        .into_any_element()
}

/// The composer's thinking chip, with its picker when open. Hidden for providers that decide
/// their own reasoning.
pub fn thinking_chip(ctrl: &Arc<AppController>, palette: &GestuPalette) -> Option<AnyElement> {
    let menu = ctrl.thinking_menu();
    if !menu.adjustable {
        return None;
    }
    let open = ctrl.composer_menu() == Some(ComposerMenu::Thinking);
    let label = format!("Thinking · {}", thinking_label(menu.current));
    let lead = match menu.current {
        ThinkingDepth::Off => IconName::Zap,
        ThinkingDepth::Max => IconName::BrainCircuit,
        _ => IconName::Brain,
    };
    let c = ctrl.clone();
    Some(
        div()
            .relative()
            .flex_shrink_0()
            .child(
                chip("composer-thinking-chip", lead, label, palette, open, 140.0).on_click(
                    move |_, _, cx| {
                        c.toggle_composer_menu(ComposerMenu::Thinking);
                        cx.refresh_windows();
                    },
                ),
            )
            .when(open, |el| {
                el.child(float_from_chip(
                    ctrl,
                    thinking_menu_body(ctrl, palette),
                    true,
                ))
            })
            .into_any_element(),
    )
}

/// Turbo (Full Access) toggle beside the tok/s readout: one click flips the same
/// bool + safety preset pair the phone PM toggle drives (`set_pm_turbo`), so the
/// compose bar, Settings switch, and phone always agree. On-state uses forged Danger
/// embossed metal matching the Full Access warning chrome.
pub fn turbo_chip_sized(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    compact: bool,
) -> AnyElement {
    let on = ctrl.is_full_access_effective();
    let c = ctrl.clone();
    let variant = if on {
        EmbossedVariant::Danger
    } else {
        EmbossedVariant::Neutral
    };
    let fg = if on {
        embossed_foreground(EmbossedVariant::Danger, palette, false)
    } else {
        argb_to_hsla(palette.on_surface_variant)
    };
    let label = if compact {
        if on { "Full Access" } else { "Standard" }
    } else if on {
        "Full Access · On"
    } else {
        "Full Access · Off"
    };
    let base = div()
        .id("composer-turbo-chip")
        .flex_shrink_0()
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .on_click(move |_, _, cx| {
            crate::state::set_pm_turbo(&c, !on);
            cx.refresh_windows();
        })
        .child(icon(IconName::Zap, px(13.0), fg))
        .child(
            div()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(label),
        );
    style_embossed_surface(base, variant, palette, false).into_any_element()
}

/// Quick toggle beside Turbo that turns off creating/mutating new memories while keeping existing
/// saved memories readable — especially handy in Turbo / Full Access mode.
pub fn memory_writes_chip(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    compact: bool,
) -> AnyElement {
    let sem = GestuSemantics::for_palette(palette);
    let master = ctrl.settings.is_memory_enabled();
    let writes_on = ctrl.settings.is_memory_writes_enabled();
    let c = ctrl.clone();
    let label = if writes_on {
        if compact {
            "Mem · On"
        } else {
            "Memories · On"
        }
    } else if compact {
        "Mem · Off"
    } else {
        "Memories · Off"
    };

    if writes_on {
        let fg = argb_to_hsla(palette.on_surface_variant);
        let base = div()
            .id("composer-memory-writes-chip")
            .flex_shrink_0()
            .h(px(28.0))
            .px(px(10.0))
            .rounded(px(GestuRadius::PILL))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .on_click(move |_, _, cx| {
                if !master {
                    c.settings.set_memory_enabled(true);
                    c.settings.set_memory_writes_enabled(true);
                } else {
                    c.settings.set_memory_writes_enabled(false);
                }
                cx.refresh_windows();
            })
            .child(icon(IconName::Bookmark, px(13.0), fg))
            .child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .child(label),
            );
        return style_embossed_surface(base, EmbossedVariant::Neutral, palette, false)
            .into_any_element();
    }

    // Paused warning state: embossed warning-tinted hardware pill with hover lift + active recess.
    let dark = palette.dark;
    let rest_top = lighten_argb(sem.status_warn_container, if dark { 0.12 } else { 0.16 });
    let rest_bot = darken_argb(sem.status_warn_container, if dark { 0.16 } else { 0.08 });
    let hover_top = lighten_argb(sem.status_warn_container, if dark { 0.18 } else { 0.24 });
    let hover_bot = darken_argb(sem.status_warn_container, if dark { 0.10 } else { 0.04 });
    let active_top = darken_argb(sem.status_warn_container, 0.14);
    let active_bot = darken_argb(sem.status_warn_container, 0.22);
    let spec_tint = lighten_argb(sem.status_warn, 0.72);
    let fg = argb_to_hsla(sem.on_status_warn_container);
    let rest_border = argb_alpha(sem.status_warn, 0.56);
    let hover_border = argb_alpha(sem.status_warn, 0.80);
    let focus_border = argb_to_hsla(palette.primary);

    div()
        .id("composer-memory-writes-chip")
        .cursor_pointer()
        .flex_shrink_0()
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(GestuRadius::PILL))
        .border_1()
        .border_color(rest_border)
        .bg(linear_gradient(
            180.0,
            linear_color_stop(argb_to_hsla(rest_top), 0.0),
            linear_color_stop(argb_to_hsla(rest_bot), 1.0),
        ))
        .shadow(vec![
            BoxShadow::new(px(0.0), px(1.5), argb_alpha(0xFF00_0000, if dark { 0.30 } else { 0.12 }))
                .blur_radius(px(4.5)),
            BoxShadow::new(px(0.0), px(2.0), argb_alpha(spec_tint, if dark { 0.28 } else { 0.65 }))
                .blur_radius(px(0.75))
                .inset(),
            BoxShadow::new(px(0.0), px(-2.25), argb_alpha(0xFF00_0000, if dark { 0.28 } else { 0.10 }))
                .blur_radius(px(1.0))
                .inset(),
        ])
        .hover(move |s| {
            s.bg(linear_gradient(
                180.0,
                linear_color_stop(argb_to_hsla(hover_top), 0.0),
                linear_color_stop(argb_to_hsla(hover_bot), 1.0),
            ))
            .border_color(hover_border)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(2.5), argb_alpha(0xFF00_0000, if dark { 0.36 } else { 0.16 }))
                    .blur_radius(px(6.5)),
                BoxShadow::new(px(0.0), px(2.0), argb_alpha(spec_tint, if dark { 0.36 } else { 0.78 }))
                    .blur_radius(px(0.75))
                    .inset(),
            ])
        })
        .active(move |s| {
            s.bg(linear_gradient(
                180.0,
                linear_color_stop(argb_to_hsla(active_top), 0.0),
                linear_color_stop(argb_to_hsla(active_bot), 1.0),
            ))
            .shadow(vec![
                BoxShadow::new(px(0.0), px(2.5), argb_alpha(0xFF00_0000, if dark { 0.42 } else { 0.22 }))
                    .blur_radius(px(2.5))
                    .inset(),
            ])
        })
        .focus_visible(move |s| s.border_color(focus_border))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .on_click(move |_, _, cx| {
            if !master {
                c.settings.set_memory_enabled(true);
                c.settings.set_memory_writes_enabled(true);
            } else {
                c.settings.set_memory_writes_enabled(true);
            }
            cx.refresh_windows();
        })
        .child(icon(IconName::Pause, px(13.0), fg))
        .child(
            div()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(label),
        )
        .into_any_element()
}

/// Chat top-header `⋯` dot menu containing collapsed and secondary controls.
pub fn header_overflow_button(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    win_width_px: f32,
    open_focus_count: usize,
    alert_color: Option<u32>,
) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::HeaderOverflow);
    let c_toggle = ctrl.clone();

    let full_access = ctrl.is_full_access_effective();
    let mem_master = ctrl.settings.is_memory_enabled();
    let mem_writes = ctrl.settings.is_memory_writes_enabled();
    let dry_run = ctrl.settings.dry_run_mode();
    let theme_name = ctrl.settings.theme_mode().display_name();

    let c_mem = ctrl.clone();
    let c_turbo = ctrl.clone();
    let c_dry = ctrl.clone();
    let c_today = ctrl.clone();
    let c_theme = ctrl.clone();
    let c_settings = ctrl.clone();

    let panel_w = (win_width_px - 24.0).clamp(240.0, 290.0);

    let work_ctrl = ctrl.clone();
    let work_enabled = super::work::enabled(ctrl);
    let agent_ctrl = ctrl.clone();
    let panel_enabled = super::agents::enabled(ctrl);
    let body = popover_panel(palette, panel_w)
        .child(menu_row(
            "header-work".into(),
            IconName::ListChecks,
            "Work".into(),
            Some("Tasks, artifacts and files created".into()),
            work_enabled,
            false,
            palette,
            move |_, cx| {
                super::work::show(&work_ctrl, !work_enabled);
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "header-agents".into(),
            IconName::Bot,
            "Subagents".into(),
            Some("Show progress and results on the right".into()),
            panel_enabled,
            false,
            palette,
            move |_, cx| {
                super::agents::show(&agent_ctrl, !panel_enabled);
                cx.refresh_windows();
            },
        ))
        .child(section_label("Session Controls", palette))
        .child(menu_row(
            "hdr-ovf-memory-writes".into(),
            if mem_writes {
                IconName::Bookmark
            } else {
                IconName::Pause
            },
            if mem_writes {
                "Making memories: On".into()
            } else {
                "Making memories: Off".into()
            },
            Some(if !mem_master {
                "Memory disabled in Settings (click to enable)".into()
            } else if mem_writes {
                "Click to pause creating new memories".into()
            } else {
                "Existing memories stay readable · paused even in Turbo".into()
            }),
            !mem_writes,
            false,
            palette,
            move |_, cx| {
                if !mem_master {
                    c_mem.settings.set_memory_enabled(true);
                    c_mem.settings.set_memory_writes_enabled(true);
                } else {
                    c_mem.settings.set_memory_writes_enabled(!mem_writes);
                }
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "hdr-ovf-turbo".into(),
            IconName::Zap,
            if full_access {
                "Full Access: On".into()
            } else {
                "Full Access: Off".into()
            },
            Some(if full_access {
                "Auto-approves everything except deleting files · click to disable".into()
            } else {
                "Auto-approve all permissions except deleting files".into()
            }),
            full_access,
            false,
            palette,
            move |_, cx| {
                crate::state::set_pm_turbo(&c_turbo, !full_access);
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "hdr-ovf-dry-run".into(),
            IconName::Eye,
            if dry_run {
                "Dry-Run Mode: On".into()
            } else {
                "Dry-Run Mode: Off".into()
            },
            Some("Simulate write tools without touching disk".into()),
            dry_run,
            false,
            palette,
            move |_, cx| {
                c_dry.toggle_dry_run();
                cx.refresh_windows();
            },
        ))
        .child(divider(palette))
        .child(section_label("Workspace & View", palette))
        .child(menu_row(
            "hdr-ovf-today".into(),
            IconName::CalendarDays,
            if open_focus_count > 0 {
                format!("Today ({open_focus_count})")
            } else {
                "Today".into()
            },
            Some("Open focus & schedule view".into()),
            false,
            false,
            palette,
            move |win, cx| {
                c_today.set_composer_menu(None);
                let w = f32::from(win.bounds().size.width);
                if w >= 1180.0 {
                    let prev = c_today.today_drawer_open.load(Ordering::SeqCst);
                    c_today.today_drawer_open.store(!prev, Ordering::SeqCst);
                } else {
                    *write_recover(&c_today.active_route) = AppRoute::Today;
                }
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "hdr-ovf-theme".into(),
            IconName::Palette,
            format!("Theme · {theme_name}"),
            Some("Click to cycle theme".into()),
            false,
            false,
            palette,
            move |_, cx| {
                let all = ThemeMode::ALL;
                let cur = c_theme.settings.theme_mode();
                let idx = all.iter().position(|&m| m == cur).unwrap_or(0);
                let next = all[(idx + 1) % all.len()];
                c_theme.settings.set_theme_mode(next);
                let _ = c_theme.ui_tx.send(UiNotification::ThemeChanged);
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "hdr-ovf-settings".into(),
            IconName::Settings,
            "Settings…".into(),
            None,
            false,
            false,
            palette,
            move |_, cx| {
                open_settings_section(&c_settings, SettingsSection::General);
                cx.refresh_windows();
            },
        ));

    div()
        .relative()
        .flex_shrink_0()
        .child(dot_menu_trigger(
            "header-overflow-btn",
            open,
            alert_color,
            palette,
            move |_, cx| {
                c_toggle.toggle_composer_menu(ComposerMenu::HeaderOverflow);
                cx.refresh_windows();
            },
        ))
        .when(open, |el| {
            el.child(float_from_chip_aligned(ctrl, body, false, true))
        })
        .into_any_element()
}

/// Composer action-row `⋯` dot menu holding collapsed chips (Thinking, Memory creation, Turbo, Local Engine).
pub fn composer_overflow_button(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    win_width_px: f32,
    include_thinking: bool,
    include_memory: bool,
    include_turbo: bool,
) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::ComposerOverflow);
    let sem = GestuSemantics::for_palette(palette);
    let c_toggle = ctrl.clone();

    let full_access = ctrl.is_full_access_effective();
    let mem_master = ctrl.settings.is_memory_enabled();
    let mem_writes = ctrl.settings.is_memory_writes_enabled();
    let alert_color = if include_turbo && full_access {
        Some(palette.error)
    } else if include_memory && !mem_writes {
        Some(sem.status_warn)
    } else {
        None
    };

    let panel_w = (win_width_px - 24.0).clamp(240.0, 290.0);
    let mut body =
        popover_panel(palette, panel_w).child(section_label("Composer Options", palette));

    if include_memory {
        let c_mem = ctrl.clone();
        body = body.child(menu_row(
            "comp-ovf-memory".into(),
            if mem_writes {
                IconName::Bookmark
            } else {
                IconName::Pause
            },
            if mem_writes {
                "Making memories: On".into()
            } else {
                "Making memories: Off".into()
            },
            Some(if mem_writes {
                "Pause creating new memories".into()
            } else {
                "Paused · existing memories remain readable".into()
            }),
            !mem_writes,
            false,
            palette,
            move |_, cx| {
                if !mem_master {
                    c_mem.settings.set_memory_enabled(true);
                    c_mem.settings.set_memory_writes_enabled(true);
                } else {
                    c_mem.settings.set_memory_writes_enabled(!mem_writes);
                }
                cx.refresh_windows();
            },
        ));
    }

    if include_turbo {
        let c_turbo = ctrl.clone();
        body = body.child(menu_row(
            "comp-ovf-turbo".into(),
            IconName::Zap,
            if full_access {
                "Full Access · On".into()
            } else {
                "Full Access · Off".into()
            },
            Some("Auto-approve all permissions except deleting files".into()),
            full_access,
            false,
            palette,
            move |_, cx| {
                crate::state::set_pm_turbo(&c_turbo, !full_access);
                cx.refresh_windows();
            },
        ));
    }

    if include_thinking {
        let th_menu = ctrl.thinking_menu();
        if th_menu.adjustable {
            body = body
                .child(divider(palette))
                .child(section_label("Thinking", palette));
            for depth in th_menu.options {
                let c_th = ctrl.clone();
                let lead = match depth {
                    ThinkingDepth::Off => IconName::Zap,
                    ThinkingDepth::Default => IconName::Sparkles,
                    ThinkingDepth::Max => IconName::BrainCircuit,
                    _ => IconName::Brain,
                };
                body = body.child(menu_row(
                    SharedString::from(format!("comp-ovf-th-{}", thinking_label(depth))),
                    lead,
                    thinking_label(depth).into(),
                    Some(thinking_hint(depth, th_menu.is_local)),
                    depth == th_menu.current,
                    false,
                    palette,
                    move |_, cx| {
                        c_th.set_active_thinking(depth);
                        c_th.set_composer_menu(None);
                        cx.refresh_windows();
                    },
                ));
            }
        }
    }

    if ctrl.active_is_local() {
        let badge = ctrl.local_engine_badge();
        let (title, caption, can_load) = match badge {
            LocalEngineBadge::Idle => (
                "Local engine · Not loaded".to_string(),
                Some("Click to warm up local model".to_string()),
                true,
            ),
            LocalEngineBadge::Loading(secs) => {
                (format!("Loading local model · {secs}s"), None, false)
            }
            LocalEngineBadge::Ready(tps) => (
                match tps {
                    Some(t) => format!("Local engine · Ready ({t:.0} tok/s)"),
                    None => "Local engine · Ready".to_string(),
                },
                None,
                false,
            ),
            LocalEngineBadge::Error(e) => (
                "Local engine · Load failed".to_string(),
                Some(e.chars().take(60).collect()),
                true,
            ),
        };
        let c_loc = ctrl.clone();
        body = body.child(divider(palette)).child(menu_row(
            "comp-ovf-local".into(),
            IconName::Cpu,
            title,
            caption,
            false,
            false,
            palette,
            move |_, cx| {
                if can_load {
                    c_loc.warm_up_local_model();
                    c_loc.set_composer_menu(None);
                    cx.refresh_windows();
                }
            },
        ));
    }

    div()
        .relative()
        .flex_shrink_0()
        .child(dot_menu_trigger(
            "composer-overflow-btn",
            open,
            alert_color,
            palette,
            move |_, cx| {
                c_toggle.toggle_composer_menu(ComposerMenu::ComposerOverflow);
                cx.refresh_windows();
            },
        ))
        .when(open, |el| {
            el.child(float_from_chip_aligned(ctrl, body, true, true))
        })
        .into_any_element()
}

/// Settings top-bar `⋯` dot menu holding Today / Studio / Ledger jump links on narrow windows.
pub fn settings_overflow_button(ctrl: &Arc<AppController>, palette: &GestuPalette) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::SettingsOverflow);
    let c_toggle = ctrl.clone();
    let c_today = ctrl.clone();
    let c_studio = ctrl.clone();
    let c_ledger = ctrl.clone();

    let body = popover_panel(palette, 220.0)
        .child(section_label("Navigate", palette))
        .child(menu_row(
            "set-ovf-today".into(),
            IconName::CalendarDays,
            "Today".into(),
            None,
            false,
            false,
            palette,
            move |_, cx| {
                c_today.set_composer_menu(None);
                *write_recover(&c_today.active_route) = AppRoute::Today;
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "set-ovf-studio".into(),
            IconName::Sparkles,
            "Studio".into(),
            None,
            false,
            false,
            palette,
            move |_, cx| {
                c_studio.set_composer_menu(None);
                *write_recover(&c_studio.active_route) = AppRoute::Studio;
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "set-ovf-ledger".into(),
            IconName::Activity,
            "Ledger".into(),
            None,
            false,
            false,
            palette,
            move |_, cx| {
                c_ledger.set_composer_menu(None);
                *write_recover(&c_ledger.active_route) = AppRoute::Ledger;
                cx.refresh_windows();
            },
        ));

    div()
        .relative()
        .flex_shrink_0()
        .child(dot_menu_trigger(
            "settings-overflow-btn",
            open,
            None,
            palette,
            move |_, cx| {
                c_toggle.toggle_composer_menu(ComposerMenu::SettingsOverflow);
                cx.refresh_windows();
            },
        ))
        .when(open, |el| {
            el.child(float_from_chip_aligned(ctrl, body, false, true))
        })
        .into_any_element()
}

/// Harness top-bar `⋯` dot menu holding Sandbox / Plan / Follow / Split / Inspector on narrow windows.
pub fn harness_overflow_button(
    ctrl: &Arc<AppController>,
    harness: &Arc<HarnessWorkspaceState>,
    palette: &GestuPalette,
    win_width_px: f32,
) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::HarnessOverflow);
    let c_toggle = ctrl.clone();
    let sandbox = harness.sandbox_mode();
    let plan_mode = harness.plan_mode();
    let follow_enabled = harness.follow_enabled();
    let split_on = harness.center_split();
    let inspector_open = harness.inspector_open();

    let h_plan = harness.clone();
    let h_follow = harness.clone();
    let h_split = harness.clone();
    let h_insp = harness.clone();

    let panel_w = (win_width_px - 24.0).clamp(240.0, 280.0);
    let mut body = popover_panel(palette, panel_w).child(section_label("Sandbox Mode", palette));
    for &mode in HarnessSandboxMode::ALL {
        let h_m = harness.clone();
        body = body.child(menu_row(
            SharedString::from(format!("har-ovf-sb-{mode:?}")),
            IconName::Shield,
            mode.label().into(),
            None,
            mode == sandbox,
            false,
            palette,
            move |_, cx| {
                h_m.set_sandbox_mode(mode);
                cx.refresh_windows();
            },
        ));
    }
    body = body
        .child(divider(palette))
        .child(section_label("Workspace Controls", palette))
        .child(menu_row(
            "har-ovf-plan".into(),
            IconName::Compass,
            if plan_mode {
                "Plan Mode: On".into()
            } else {
                "Plan Mode".into()
            },
            None,
            plan_mode,
            false,
            palette,
            move |_, cx| {
                h_plan.toggle_plan_mode();
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "har-ovf-follow".into(),
            IconName::Eye,
            if follow_enabled {
                "Follow: On".into()
            } else {
                "Follow".into()
            },
            None,
            follow_enabled,
            false,
            palette,
            move |_, cx| {
                h_follow.set_follow_enabled(!follow_enabled);
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "har-ovf-split".into(),
            IconName::Layers,
            if split_on {
                "Split Preview: On".into()
            } else {
                "Split Preview".into()
            },
            None,
            split_on,
            false,
            palette,
            move |_, cx| {
                h_split.set_center_split(!split_on);
                cx.refresh_windows();
            },
        ))
        .child(menu_row(
            "har-ovf-inspector".into(),
            if inspector_open {
                IconName::PanelRightClose
            } else {
                IconName::PanelRightOpen
            },
            if inspector_open {
                "Hide Inspector".into()
            } else {
                "Show Inspector".into()
            },
            None,
            inspector_open,
            false,
            palette,
            move |_, cx| {
                h_insp.toggle_inspector();
                cx.refresh_windows();
            },
        ));

    div()
        .relative()
        .flex_shrink_0()
        .child(dot_menu_trigger(
            "harness-overflow-btn",
            open,
            None,
            palette,
            move |_, cx| {
                c_toggle.toggle_composer_menu(ComposerMenu::HarnessOverflow);
                cx.refresh_windows();
            },
        ))
        .when(open, |el| {
            el.child(float_from_chip_aligned(ctrl, body, false, true))
        })
        .into_any_element()
}

/// The local engine's readout beside the chips: loading time, speed, or the failure.
pub fn local_engine_pill(ctrl: &Arc<AppController>, palette: &GestuPalette) -> Option<AnyElement> {
    let sem = GestuSemantics::for_palette(palette);
    let badge = ctrl.local_engine_badge();
    let (lead, text, color, retry) = match badge {
        LocalEngineBadge::Idle => {
            if !ctrl.active_is_local() {
                return None;
            }
            (
                IconName::HardDrive,
                "Not loaded · click to load".to_string(),
                palette.on_surface_variant,
                true,
            )
        }
        LocalEngineBadge::Loading(secs) => (
            IconName::LoaderCircle,
            format!("Loading model · {secs}s"),
            palette.primary,
            false,
        ),
        LocalEngineBadge::Ready(tps) => (
            IconName::Gauge,
            match tps {
                Some(t) => format!("Ready · {t:.0} tok/s"),
                None => "Ready".to_string(),
            },
            sem.status_ok,
            false,
        ),
        LocalEngineBadge::Error(e) => (
            IconName::RefreshCw,
            format!(
                "Load failed — retry ({})",
                e.chars().take(60).collect::<String>()
            ),
            palette.error,
            true,
        ),
    };
    let c = ctrl.clone();
    let base = div()
        .id("local-engine-pill")
        .flex_shrink_1()
        .min_w_0()
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(icon(lead, px(13.0), argb_to_hsla(color)))
        .child(
            div()
                .truncate()
                .text_size(px(11.5))
                .text_color(argb_to_hsla(color))
                .child(text),
        );
    let pill = if retry {
        style_embossed_surface(base, EmbossedVariant::Ghost, palette, false).on_click(
            move |_, _, cx| {
                c.warm_up_local_model();
                cx.refresh_windows();
            },
        )
    } else {
        base
    };
    Some(pill.into_any_element())
}

pub fn reply_actions(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    index: usize,
    compact: bool,
    regenerate: impl IntoElement,
    branch: impl IntoElement,
) -> AnyElement {
    if !compact {
        return div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(regenerate)
            .child(branch)
            .into_any_element();
    }
    let which = ComposerMenu::ReplyActions(index);
    let open = ctrl.composer_menu() == Some(which);
    let c = ctrl.clone();
    div()
        .relative()
        .flex_shrink_0()
        .child(dot_menu_trigger(
            SharedString::from(format!("reply-options-{index}")),
            open,
            None,
            palette,
            move |_, cx| {
                c.toggle_composer_menu(which);
                cx.refresh_windows();
            },
        ))
        .when(open, |el| {
            el.child(float_from_chip(
                ctrl,
                popover_panel(palette, 166.).child(regenerate).child(branch),
                false,
            ))
        })
        .into_any_element()
}

/// Replace the rail with a menu when there isn't room to keep its buttons visible.
pub fn navigation_button(ctrl: &Arc<AppController>, palette: &GestuPalette) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::Navigation);
    let c = ctrl.clone();
    let trigger = icon_button(
        "chat-navigation",
        IconName::List,
        palette,
        open,
        move |_, cx| {
            c.toggle_composer_menu(ComposerMenu::Navigation);
            cx.refresh_windows();
        },
    );
    let el = div().relative().flex_shrink_0().child(trigger);
    if !open {
        return el.into_any_element();
    }
    let c = ctrl.clone();
    let mut menu = popover_panel(palette, 284.).child(menu_row(
        "nav-new".into(),
        IconName::MessageSquarePlus,
        "New chat".into(),
        None,
        false,
        false,
        palette,
        move |_, cx| {
            c.set_composer_menu(None);
            c.new_conversation();
            cx.refresh_windows();
        },
    ));
    for (target, label, glyph) in [
        (AppRoute::Chat, "Chat", IconName::MessageSquare),
        (AppRoute::Ledger, "Ledger", IconName::Activity),
        (AppRoute::Today, "Today", IconName::CalendarDays),
        (AppRoute::Studio, "Studio", IconName::Sparkles),
        (AppRoute::Settings, "Settings", IconName::Settings),
    ] {
        let c = ctrl.clone();
        menu = menu.child(menu_row(
            SharedString::from(format!("nav-{label}")),
            glyph,
            label.into(),
            None,
            false,
            false,
            palette,
            move |_, cx| {
                c.set_composer_menu(None);
                *write_recover(&c.active_route) = target;
                cx.refresh_windows();
            },
        ));
    }
    menu = menu
        .child(divider(palette))
        .child(section_label("Chats", palette));
    let current = read_recover(&ctrl.current_conversation_id).clone();
    let chats = Arc::clone(&*read_recover(&ctrl.saved_conversations));
    for chat in chats.iter() {
        let c = ctrl.clone();
        let id = chat.id.clone();
        let name = if chat.title.trim().is_empty() {
            "New chat".to_string()
        } else {
            chat.title.clone()
        };
        menu = menu.child(menu_row(
            SharedString::from(format!("nav-chat-{id}")),
            IconName::MessageSquare,
            name,
            None,
            current == id,
            false,
            palette,
            move |_, cx| {
                c.set_composer_menu(None);
                *write_recover(&c.active_route) = AppRoute::Chat;
                c.select_conversation(&id);
                cx.refresh_windows();
            },
        ));
    }
    el.child(float_from_chip(ctrl, menu, false))
        .into_any_element()
}
