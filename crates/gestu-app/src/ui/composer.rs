//! The composer's controls: the model chip and its picker, the thinking chip and its picker, the
//! local engine readout, and the icon buttons on the composer's toolbar.
//!
//! Both pickers open cleanly above the composer (clearing the textarea) or below the header pill,
//! and close on a click anywhere else; the shell draws the click-away layer while one is open.

use std::sync::Arc;
use crate::turn_runtime::{read_recover, write_recover};

use gpui_kit::assets::IconName;
use gpui_kit::{
    Anchor, AnyElement, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, anchored, deferred, div, point,
    prelude::FluentBuilder as _, px,
};

use crate::icons::icon;
use crate::model_picker::{
    LocalEngineBadge, ModelChoice, ModelChoiceKind, thinking_hint, thinking_label,
};
use crate::state::{AppController, AppRoute, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, GestuSemantics, GestuSpacing};
use gestu_llm::stream::ThinkingDepth;

/// Which composer popover is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerMenu {
    /// The model picker, opened from the composer chip (opens upward above the composer).
    Model,
    /// The model picker, opened from the header pill (opens downward).
    HeaderModel,
    /// The thinking-level picker (opens upward above the composer).
    Thinking,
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

/// A round, borderless icon button for the composer toolbar.
pub fn icon_button(
    id: impl Into<SharedString>,
    name: IconName,
    palette: &GestuPalette,
    active: bool,
    on_click: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let fg = if active {
        argb_to_hsla(palette.on_secondary_container)
    } else {
        argb_to_hsla(palette.on_surface_variant)
    };
    div()
        .id(id.into())
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(34.0))
        .h(px(34.0))
        .rounded(px(GestuRadius::PILL))
        .flex()
        .items_center()
        .justify_center()
        .when(active, |el| {
            el.bg(argb_to_hsla(palette.secondary_container))
                .border_1()
                .border_color(argb_alpha(palette.secondary, 0.45))
        })
        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(icon(name, px(16.5), fg))
}

/// A quiet pill chip: leading icon, label, trailing chevron.
fn chip(
    id: &'static str,
    lead: IconName,
    label: String,
    palette: &GestuPalette,
    open: bool,
    max_label_w: f32,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let line = hairline(palette);
    div()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .h(px(32.0))
        .pl(px(10.0))
        .pr(px(8.0))
        .rounded(px(GestuRadius::PILL))
        .border_1()
        .border_color(if open {
            argb_alpha(palette.secondary, 0.55)
        } else {
            line
        })
        .bg(if open {
            argb_to_hsla(palette.secondary_container)
        } else {
            argb_to_hsla(palette.surface_container)
        })
        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_highest)))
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
        ))
}

/// The floating panel a picker draws into.
fn popover_panel(palette: &GestuPalette, width: f32) -> gpui_kit::Div {
    div()
        .w(px(width))
        .max_h(px(340.0))
        .p(px(GestuSpacing::COMPACT))
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(argb_to_hsla(palette.outline_variant))
        .bg(argb_to_hsla(palette.surface_container))
        .shadow_lg()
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
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(GestuRadius::CONTROL))
        .when(selected, |el| {
            el.bg(argb_to_hsla(palette.secondary_container))
                .border_1()
                .border_color(argb_alpha(palette.secondary, 0.42))
        })
        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.07)))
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
                            .truncate()
                            .text_size(px(11.0))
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
        })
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
        .id("model-menu-scroll")
        .w_full()
        .max_h(px(210.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(2.0));

    let row_for = |choice: ModelChoice, idx: usize| -> AnyElement {
        let c = ctrl.clone();
        let busy =
            choice.active && loading && matches!(choice.kind, ModelChoiceKind::LocalFile(_));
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
                    "Add a folder of local models to run them in place."
                        .to_string()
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
        .when(!ctrl.settings.total_privacy_mode(), |panel| panel.child(menu_row(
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
        )))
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
            "Services, cloud trial & plans…".into(),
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
/// textarea) when opened upward, or below the header pill when opened downward.
fn float_from_chip(body: gpui_kit::Div, upward: bool) -> AnyElement {
    let (anchor, offset) = if upward {
        // Clear the textarea + composer top padding cleanly above the bottom toolbar row.
        (Anchor::BottomLeft, point(px(0.0), px(-68.0)))
    } else {
        (Anchor::TopLeft, point(px(0.0), px(38.0)))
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
                    .child(div().id("composer-popover").occlude().child(body)),
            )
            .with_priority(2),
        )
        .into_any_element()
}

/// The composer's model chip, with its picker when open.
pub fn model_chip(ctrl: &Arc<AppController>, palette: &GestuPalette) -> AnyElement {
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
        .flex_shrink_0()
        .child(
            chip("composer-model-chip", lead, model, palette, open, 210.0).on_click(
                move |_, _, cx| {
                    c.toggle_composer_menu(ComposerMenu::Model);
                    cx.refresh_windows();
                },
            ),
        )
        .when(open, |el| {
            el.child(float_from_chip(model_menu_body(ctrl, palette), true))
        })
        .into_any_element()
}

/// The header's provider/model pill, which opens the same picker downward.
pub fn header_model_pill(ctrl: &Arc<AppController>, palette: &GestuPalette) -> AnyElement {
    let open = ctrl.composer_menu() == Some(ComposerMenu::HeaderModel);
    let (provider, model) = ctrl.active_provider_label();
    let lead = if ctrl.active_is_local() {
        IconName::Cpu
    } else {
        IconName::Cloud
    };
    let c = ctrl.clone();
    div()
        .relative()
        .min_w_0()
        .child(
            chip(
                "header-model-pill",
                lead,
                format!("{provider} · {model}"),
                palette,
                open,
                320.0,
            )
            .on_click(move |_, _, cx| {
                c.toggle_composer_menu(ComposerMenu::HeaderModel);
                cx.refresh_windows();
            }),
        )
        .when(open, |el| {
            el.child(float_from_chip(model_menu_body(ctrl, palette), false))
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
                el.child(float_from_chip(thinking_menu_body(ctrl, palette), true))
            })
            .into_any_element(),
    )
}

/// Turbo (Full Access) toggle beside the tok/s readout: one click flips the same
/// bool + safety preset pair the phone PM toggle drives (`set_pm_turbo`), so the
/// compose bar, Settings switch, and phone always agree. On-state reads as a
/// caution (error container), matching the Full Access warning card.
pub fn turbo_chip(ctrl: &Arc<AppController>, palette: &GestuPalette) -> AnyElement {
    let on = ctrl.settings.is_full_access_mode();
    let c = ctrl.clone();
    let (bg, fg) = if on {
        (
            argb_to_hsla(palette.error_container),
            argb_to_hsla(palette.error),
        )
    } else {
        (
            argb_to_hsla(palette.surface_container),
            argb_to_hsla(palette.on_surface_variant),
        )
    };
    div()
        .id("composer-turbo-chip")
        .cursor_pointer()
        .flex_shrink_0()
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(GestuRadius::PILL))
        .bg(bg)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .hover(|s| s.opacity(0.90))
        .on_click(move |_, _, cx| {
            crate::state::set_pm_turbo(&c, !on);
            cx.refresh_windows();
        })
        .child(icon(IconName::Zap, px(13.0), fg))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(if on { "Turbo · On" } else { "Turbo · Off" }),
        )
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
    Some(
        div()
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
            .when(retry, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(argb_alpha(palette.on_background, 0.06)))
                    .on_click(move |_, _, cx| {
                        c.warm_up_local_model();
                        cx.refresh_windows();
                    })
            })
            .child(icon(lead, px(13.0), argb_to_hsla(color)))
            .child(
                div()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(argb_to_hsla(color))
                    .child(text),
            )
            .into_any_element(),
    )
}
