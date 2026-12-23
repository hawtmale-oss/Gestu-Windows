//! Shared Settings UI building blocks built on [`crate::ui::tokens`].
//!
//! Enforces Gestu's two-tone visual grammar:
//! - Gold (`primary`) for advisor accents, enabled switches, primary CTAs, and active highlight rings.
//! - Frost (`secondary` / `secondary_container`) for selected rail rows, active filter/option chips,
//!   and chosen theme tiles.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::{
    App, BoxShadow, Div, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::theme::{
    GestuPalette, argb_alpha, argb_to_hsla, darken_argb, hairline, lerp_argb, lighten_argb,
};
use crate::ui::tokens::{
    EmbossedVariant, GestuRadius, GestuSemantics, GestuSpacing, card_plate, embossed_button,
    embossed_chip, pill_switch, recessed_well, row_icon_tile, section_icon_tile,
    style_embossed_surface,
};

/// A search result points to one card. Keep its focus handle alive after the ring fades.
#[derive(Clone)]
pub struct CardTarget {
    pub highlighted: bool,
    focus_control: bool,
    anchor: Option<(gpui_kit::ScrollAnchor, gpui_kit::FocusHandle, String)>,
}

impl From<bool> for CardTarget {
    fn from(highlighted: bool) -> Self {
        Self {
            highlighted,
            focus_control: false,
            anchor: None,
        }
    }
}

impl CardTarget {
    pub fn jump(
        scroll: gpui_kit::ScrollHandle,
        focus_control: bool,
        label: String,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let anchor = gpui_kit::ScrollAnchor::for_handle(scroll);
        let focus = cx.focus_handle();
        // scroll_to queues its own next-frame callback. Register it first so
        // the measured offset is applied before focus and the redraw below.
        anchor.scroll_to(window, cx);
        let handle = focus.clone();
        window.on_next_frame(move |window, cx| {
            handle.focus(window, cx);
            cx.refresh_windows();
        });
        Self {
            highlighted: true,
            focus_control,
            anchor: Some((anchor, focus, label)),
        }
    }

    pub fn control_focus(&self) -> Option<gpui_kit::FocusHandle> {
        self.anchor
            .as_ref()
            .filter(|_| self.focus_control)
            .map(|(_, handle, _)| handle.clone())
    }

    /// Dynamic hits attach directly to the named row control, never to the
    /// enclosing group whose header may be several screens away.
    pub fn control<E: StatefulInteractiveElement>(self, element: E, checked: Option<bool>) -> E {
        let Some((anchor, focus, label)) = self.anchor else {
            return element;
        };
        let element = element
            .anchor_scroll(Some(anchor))
            .track_focus(&focus)
            .aria_label(label)
            .accessibility_id("settings-result-destination");
        if let Some(enabled) = checked {
            element
                .role(gpui_kit::Role::Switch)
                .aria_toggled(enabled.into())
        } else {
            element.role(gpui_kit::Role::Button)
        }
    }

    pub fn wrap(self, card: Div) -> Div {
        let Some((anchor, focus, label)) = self.anchor else {
            return card;
        };
        div().w_full().min_w_0().child(
            card.id("settings-result-destination")
                .anchor_scroll(Some(anchor))
                .when(!self.focus_control, |el| el.track_focus(&focus))
                .role(gpui_kit::Role::Group)
                .aria_label(label)
                .accessibility_id("settings-result-destination"),
        )
    }
}

/// Convenience wrapper returning a 16 px Settings card built on [`tokens::card_plate`] with a
/// subtle top accent sheen and an optional `1.5 px` primary highlight ring when jumped to from search.
pub fn settings_card_with(
    palette: &GestuPalette,
    target: impl Into<CardTarget>,
    build: impl FnOnce(Div) -> Div,
) -> Div {
    let target = target.into();
    let highlighted = target.highlighted;
    let mut card = card_plate(palette)
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col();

    if highlighted {
        let oled = palette.is_oled();
        let top = lerp_argb(
            palette.surface_container,
            palette.primary,
            if oled { 0.11 } else if palette.dark { 0.12 } else { 0.09 },
        );
        let bot = if oled {
            palette.surface_container_lowest
        } else {
            palette.surface_container_low
        };
        card = card
            .border_2()
            .border_color(argb_alpha(palette.primary, if oled { 0.78 } else { 0.62 }))
            .bg(linear_gradient(
                180.0,
                linear_color_stop(argb_to_hsla(top), 0.0),
                linear_color_stop(argb_to_hsla(bot), 1.0),
            ))
            .shadow(vec![
                BoxShadow::new(
                    px(0.0),
                    px(4.0),
                    argb_alpha(palette.primary, if oled { 0.24 } else { 0.18 }),
                )
                .blur_radius(px(16.0)),
                BoxShadow::new(
                    px(0.0),
                    px(2.0),
                    argb_alpha(lighten_argb(palette.primary, 0.55), 0.30),
                )
                .blur_radius(px(1.0))
                .inset(),
            ]);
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

    target.wrap(
        card.child(div().w_full().h(px(1.0)).bg(argb_alpha(
            palette.primary,
            if highlighted { 0.55 } else { 0.14 },
        )))
        .child(body),
    )
}

/// Card header with a 36×36 px [`tokens::section_icon_tile`], SemiBold title, and optional muted subtitle.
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
        .child(section_icon_tile(icon_name, 36.0, 17.0, palette))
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
    targeted_toggle_row(
        false.into(),
        id,
        icon_name,
        title,
        description,
        checked,
        palette,
        on_toggle,
    )
}

pub fn targeted_toggle_row(
    target: CardTarget,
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
        .border_color(if target.highlighted {
            argb_to_hsla(palette.primary)
        } else if checked {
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
        .child(target.control(
            pill_switch(id.into(), checked, palette, on_toggle),
            Some(checked),
        ))
}

/// Compact toggle row for dense lists (per-tool switches, etc.) using a real [`tokens::pill_switch`].
pub fn toggle_row_compact(
    id: impl Into<SharedString>,
    target: CardTarget,
    title: impl Into<SharedString>,
    subtitle: Option<&str>,
    checked: bool,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex_basis(px(250.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(GestuRadius::CONTROL))
        .border_1()
        .border_color(if target.highlighted {
            argb_to_hsla(palette.primary)
        } else if checked {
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
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title.into()),
                )
                .when_some(subtitle.map(str::to_string), |el, sub| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(sub),
                    )
                }),
        )
        .child(target.control(
            pill_switch(id.into(), checked, palette, on_toggle),
            Some(checked),
        ))
}

/// Selection chip (for multi-choice options like UI scale, context window, KV quant, voice presets).
/// Uses embossed Frost (`secondary_container` + `secondary@55%`) when active and recessed neutral when idle.
pub fn chip_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement + StatefulInteractiveElement {
    embossed_chip(id.into(), label, None, active, false, palette).on_click(move |_, win, cx| {
        on_click(win, cx);
    })
}

/// Embossed action button pill (Primary realm metal, Neutral slate/porcelain, or Danger).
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

/// Embossed action button pill with an optional leading Lucide icon, full hover lift, and active
/// bevel inversion.
pub fn action_pill_icon(
    id: impl Into<SharedString>,
    leading_icon: Option<IconName>,
    label: impl Into<SharedString>,
    primary: bool,
    danger: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement + StatefulInteractiveElement {
    let variant = if danger {
        EmbossedVariant::Danger
    } else if primary {
        EmbossedVariant::Primary
    } else {
        EmbossedVariant::Neutral
    };
    embossed_button(id.into(), label, leading_icon, variant, palette, false).on_click(
        move |_, win, cx| {
            on_click(win, cx);
        },
    )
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
    let (bg_argb, fg, border) = match tone {
        BadgeTone::Ok => (
            sem.status_ok_container,
            argb_to_hsla(sem.on_status_ok_container),
            argb_alpha(sem.status_ok, if palette.is_oled() { 0.56 } else { 0.44 }),
        ),
        BadgeTone::Warn => (
            sem.status_warn_container,
            argb_to_hsla(sem.on_status_warn_container),
            argb_alpha(sem.status_warn, if palette.is_oled() { 0.56 } else { 0.44 }),
        ),
        BadgeTone::Info => (
            sem.status_info_container,
            argb_to_hsla(sem.on_status_info_container),
            argb_alpha(sem.status_info, if palette.is_oled() { 0.56 } else { 0.44 }),
        ),
        BadgeTone::Error => (
            palette.error_container,
            argb_to_hsla(palette.on_error_container),
            argb_alpha(palette.error, if palette.is_oled() { 0.56 } else { 0.44 }),
        ),
        BadgeTone::Primary => (
            palette.primary_container,
            argb_to_hsla(palette.on_primary_container),
            argb_alpha(palette.primary, if palette.is_oled() { 0.54 } else { 0.42 }),
        ),
        BadgeTone::Secondary => (
            palette.secondary_container,
            argb_to_hsla(palette.on_secondary_container),
            argb_alpha(palette.secondary, if palette.is_oled() { 0.58 } else { 0.46 }),
        ),
        BadgeTone::Neutral => (
            palette.surface_container_high,
            argb_to_hsla(palette.on_surface_variant),
            if palette.is_oled() {
                argb_to_hsla(lighten_argb(palette.outline_variant, 0.20))
            } else {
                hairline(palette)
            },
        ),
    };

    div()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(GestuRadius::SNUG))
        .bg(linear_gradient(
            180.0,
            linear_color_stop(
                argb_to_hsla(lighten_argb(bg_argb, if palette.dark { 0.08 } else { 0.14 })),
                0.0,
            ),
            linear_color_stop(argb_to_hsla(bg_argb), 1.0),
        ))
        .border_1()
        .border_color(border)
        .shadow(vec![
            BoxShadow::new(
                px(0.0),
                px(1.75),
                argb_alpha(0xFFFF_FFFF, if palette.dark { 0.14 } else { 0.62 }),
            )
            .blur_radius(px(0.5))
            .inset(),
        ])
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

/// Clamp `raw` into `[min, max]` and round it to the nearest multiple of
/// `step` measured from `min` (so `min` itself is always reachable).
/// A non-positive/non-finite `step` disables quantization (plain clamp);
/// a non-finite `raw` falls back to `min`. The result is rounded to 1e-6 so
/// decimal steps (0.05, 0.15…) compare equal after arithmetic.
pub fn quantize_slider_value(raw: f32, min: f32, max: f32, step: f32) -> f32 {
    let lo = min.min(max);
    let hi = min.max(max);
    if !raw.is_finite() {
        return lo;
    }
    let clamped = raw.clamp(lo, hi);
    if step <= 0.0 || !step.is_finite() {
        return clamped;
    }
    let q = (lo + ((clamped - lo) / step).round() * step).clamp(lo, hi);
    (q * 1_000_000.0).round() / 1_000_000.0
}

/// Map a 0..=1 fraction of the track width to a quantized slider value.
pub fn slider_fraction_to_value(fraction: f32, min: f32, max: f32, step: f32) -> f32 {
    let lo = min.min(max);
    let hi = min.max(max);
    if hi <= lo {
        return lo;
    }
    let f = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    quantize_slider_value(lo + f * (hi - lo), lo, hi, step)
}

/// Fraction of the track covered by `value` (0 at `min`, 1 at `max`).
pub fn slider_value_fraction(value: f32, min: f32, max: f32) -> f32 {
    let lo = min.min(max);
    let hi = min.max(max);
    if hi <= lo || !value.is_finite() {
        return 0.0;
    }
    ((value.clamp(lo, hi) - lo) / (hi - lo)).clamp(0.0, 1.0)
}

/// Mutable drag state for one [`settings_slider`]. Held by the caller in
/// `SettingsInputs::slider_drags` (keyed by slider id) so it survives the
/// re-render triggered by every quantized step — a render-local Arc would
/// be recreated on each frame and drop the drag.
#[derive(Debug, Default)]
pub struct SliderDragState {
    /// True between mouse-down on the track/handle and mouse-up.
    dragging: bool,
    /// Last canvas-reported track bounds `(origin_x, width)` in window px.
    track: Option<(f32, f32)>,
    /// Last quantized value handed to `on_change` (dedupes dragNow emissions).
    last_emitted: Option<f32>,
}

pub type SharedSliderDragState = Arc<Mutex<SliderDragState>>;

/// Get-or-create the drag state for slider `id` in the shared map.
pub fn slider_drag_state(
    map: &Arc<RwLock<BTreeMap<String, SharedSliderDragState>>>,
    id: &str,
) -> SharedSliderDragState {
    if let Some(existing) = crate::turn_runtime::read_recover(map).get(id) {
        return existing.clone();
    }
    let fresh: SharedSliderDragState = Arc::new(Mutex::new(SliderDragState::default()));
    crate::turn_runtime::write_recover(map)
        .entry(id.to_string())
        .or_insert_with(|| fresh)
        .clone()
}

fn lock_drag(state: &SharedSliderDragState) -> std::sync::MutexGuard<'_, SliderDragState> {
    match state.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn slider_value_at_x(
    drag_state: &SharedSliderDragState,
    x: f32,
    min: f32,
    max: f32,
    step: f32,
) -> Option<f32> {
    let (left, width) = lock_drag(drag_state).track?;
    if width <= 0.0 {
        return None;
    }
    Some(slider_fraction_to_value((x - left) / width, min, max, step))
}

/// Emit `q` via `on_change` unless it equals the last emitted value.
fn slider_emit(
    drag_state: &SharedSliderDragState,
    q: f32,
    on_change: &Arc<dyn Fn(f32) + Send + Sync>,
) -> bool {
    {
        let mut state = lock_drag(drag_state);
        if state.last_emitted == Some(q) {
            return false;
        }
        state.last_emitted = Some(q);
    }
    on_change(q);
    true
}

/// Shared Settings slider (gpui-kit 0.11 ships no Slider widget).
///
/// Renders a 4 px track (`surface_container_high`, `primary` fill to the
/// current fraction), a round handle knob at the value, and the formatted
/// value label (`format(quantized_value)`) to the right of the track.
/// Pointer-down anywhere on the track/handle jumps to that position;
/// dragging continues via mouse-move tracked on this whole row (mirroring
/// the harness split-divider in `ui/harness.rs`): tracking pauses while the
/// cursor leaves the row and resumes on re-entry while held, a release
/// outside ends the drag (`on_mouse_up_out`), and a move with no button
/// pressed drops a stale drag. Track bounds come from a canvas prepaint
/// callback each frame, so position→value needs no remembered layout.
///
/// `on_change` fires only when the step-quantized value actually changes;
/// callers persist there (same setters the former chip rows used). After an
/// emission the helper refreshes windows so the new value re-renders.
///
/// Limits: mouse-only — no keyboard focus/arrow handling (same accessibility
/// level as the chip controls this replaces), and drags that leave the row
/// vertically pause updating (see above).
pub fn settings_slider(
    id: &'static str,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    format: impl Fn(f32) -> String,
    palette: &GestuPalette,
    drag_state: SharedSliderDragState,
    on_change: Arc<dyn Fn(f32) + Send + Sync>,
) -> impl IntoElement {
    let quantized = quantize_slider_value(value, min, max, step);
    let fraction = slider_value_fraction(quantized, min, max);
    // Keep the dedupe baseline in sync with externally-set values when idle.
    {
        let mut state = lock_drag(&drag_state);
        if !state.dragging {
            state.last_emitted = Some(quantized);
        }
    }

    let fill_weight = (fraction * 1000.0).round();
    let rest_weight = 1000.0 - fill_weight;

    let drag_down = drag_state.clone();
    let change_down = on_change.clone();
    let drag_move = drag_state.clone();
    let change_move = on_change.clone();
    let drag_up = drag_state.clone();
    let drag_up_out = drag_state.clone();
    let drag_canvas = drag_state.clone();

    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
            if let Some(q) = slider_value_at_x(&drag_down, f32::from(ev.position.x), min, max, step)
            {
                cx.stop_propagation();
                lock_drag(&drag_down).dragging = true;
                if slider_emit(&drag_down, q, &change_down) {
                    cx.refresh_windows();
                }
            }
        })
        .on_mouse_move(move |ev, _, cx| {
            let mut state = lock_drag(&drag_move);
            if !state.dragging {
                return;
            }
            if ev.pressed_button != Some(MouseButton::Left) {
                // Released outside the window: drop the stale drag.
                state.dragging = false;
                drop(state);
                cx.refresh_windows();
                return;
            }
            drop(state);
            if let Some(q) = slider_value_at_x(&drag_move, f32::from(ev.position.x), min, max, step)
                && slider_emit(&drag_move, q, &change_move)
            {
                cx.refresh_windows();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            let was = {
                let mut state = lock_drag(&drag_up);
                let was = state.dragging;
                state.dragging = false;
                was
            };
            if was {
                cx.refresh_windows();
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
            let was = {
                let mut state = lock_drag(&drag_up_out);
                let was = state.dragging;
                state.dragging = false;
                was
            };
            if was {
                cx.refresh_windows();
            }
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .relative()
                .h(px(22.0))
                .flex()
                .flex_row()
                .items_center()
                .child(
                    // Sunken groove track + gold gradient active fill.
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .overflow_hidden()
                        .bg(argb_to_hsla(palette.surface_container_lowest))
                        .border_1()
                        .border_color(if palette.is_oled() {
                            argb_to_hsla(lighten_argb(palette.outline_variant, 0.20))
                        } else {
                            hairline(palette)
                        })
                        .shadow(vec![
                            BoxShadow::new(
                                px(0.0),
                                px(1.5),
                                argb_alpha(0xFF00_0000, if palette.dark { 0.42 } else { 0.16 }),
                            )
                            .blur_radius(px(2.0))
                            .inset(),
                        ])
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .flex_grow(fill_weight)
                                .h_full()
                                .rounded(px(GestuRadius::PILL))
                                .bg(linear_gradient(
                                    90.0,
                                    linear_color_stop(
                                        argb_to_hsla(darken_argb(palette.primary, 0.08)),
                                        0.0,
                                    ),
                                    linear_color_stop(
                                        argb_to_hsla(lighten_argb(palette.primary, 0.14)),
                                        1.0,
                                    ),
                                ))
                                .shadow(vec![
                                    BoxShadow::new(
                                        px(0.0),
                                        px(1.0),
                                        argb_alpha(0xFFFF_FFFF, 0.30),
                                    )
                                    .blur_radius(px(0.5))
                                    .inset(),
                                ]),
                        )
                        .child(div().flex_grow(rest_weight).h_full()),
                )
                .child(
                    // Embossed circular thumb overlaid at the value fraction.
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .right(px(0.0))
                        .bottom(px(0.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(div().flex_grow(fill_weight))
                        .child(
                            div()
                                .w(px(16.0))
                                .h(px(16.0))
                                .flex_shrink_0()
                                .rounded(px(GestuRadius::PILL))
                                .bg(linear_gradient(
                                    180.0,
                                    linear_color_stop(
                                        argb_to_hsla(lighten_argb(palette.primary, 0.24)),
                                        0.0,
                                    ),
                                    linear_color_stop(
                                        argb_to_hsla(darken_argb(palette.primary, 0.12)),
                                        1.0,
                                    ),
                                ))
                                .border(px(1.5))
                                .border_color(argb_to_hsla(palette.on_primary))
                                .shadow(vec![
                                    BoxShadow::new(
                                        px(0.0),
                                        px(2.0),
                                        argb_alpha(
                                            0xFF00_0000,
                                            if palette.dark { 0.44 } else { 0.22 },
                                        ),
                                    )
                                    .blur_radius(px(4.5)),
                                    BoxShadow::new(
                                        px(0.0),
                                        px(2.0),
                                        argb_alpha(0xFFFF_FFFF, 0.55),
                                    )
                                    .blur_radius(px(0.75))
                                    .inset(),
                                ]),
                        )
                        .child(div().flex_grow(rest_weight)),
                )
                .child(
                    // Reports track bounds each frame for position→value.
                    gpui_kit::canvas(
                        move |bounds, _, _| {
                            lock_drag(&drag_canvas).track =
                                Some((f32::from(bounds.origin.x), f32::from(bounds.size.width)));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w_full()
                    .h_full(),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .min_w(px(52.0))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(argb_to_hsla(palette.on_background))
                .child(format(quantized)),
        )
}

/// One selectable row in a [`settings_dropdown`] panel.
pub struct DropdownOption {
    pub label: String,
    pub active: bool,
}

/// Compact dropdown for single-choice Settings lists (installed voices, UI
/// scale presets): a full-width button showing `current_label` with a
/// chevron, and — while `open` — a panel listing `options`. Selecting a row
/// calls `on_select(index)`; toggling the button calls `on_toggle`. Open
/// state is caller-held (one `Option<&'static str>` slot in
/// `SettingsInputs`), mirroring the other `Arc<RwLock<…>>` UI-state slots.
pub fn settings_dropdown(
    id: &'static str,
    label: &'static str,
    focus: Option<gpui_kit::FocusHandle>,
    current_label: String,
    open: bool,
    options: Vec<DropdownOption>,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    on_select: Arc<dyn Fn(usize, &mut Window, &mut App) + Send + Sync>,
) -> Div {
    let trigger = style_embossed_surface(
        div()
            .id(format!("{id}-toggle"))
            // GPUI dispatches Enter and Space as a click on the focused
            // trigger. A separate key handler would toggle it twice.
            .focusable()
            .when_some(focus, |button, handle| button.track_focus(&handle))
            .role(gpui_kit::Role::Button)
            .aria_label(format!("{label}, {current_label}"))
            .aria_expanded(open)
            .accessibility_id(format!("{id}-toggle"))
            .w_full()
            .min_w_0()
            .h(px(34.0))
            .px(px(12.0))
            .rounded(px(GestuRadius::CONTROL))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .on_click(move |_, win, cx| on_toggle(win, cx))
            .child(div().flex_1().min_w_0().truncate().child(current_label))
            .child(icon(
                if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                px(14.0),
                argb_to_hsla(palette.on_surface_variant),
            )),
        EmbossedVariant::Neutral,
        palette,
        false,
    );

    let mut root = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(trigger);

    if open {
        let dark = palette.dark;
        let oled = palette.is_oled();
        let panel = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(5.0))
            .rounded(px(GestuRadius::CONTROL))
            .border_1()
            .border_color(if oled {
                argb_to_hsla(lighten_argb(palette.outline_variant, 0.24))
            } else {
                argb_to_hsla(palette.outline_variant)
            })
            .bg(linear_gradient(
                180.0,
                linear_color_stop(
                    argb_to_hsla(if oled {
                        palette.surface_container_low
                    } else {
                        palette.surface_container_high
                    }),
                    0.0,
                ),
                linear_color_stop(
                    argb_to_hsla(if oled {
                        palette.surface_container_lowest
                    } else {
                        palette.surface_container
                    }),
                    1.0,
                ),
            ))
            .shadow(vec![
                BoxShadow::new(
                    px(0.0),
                    px(6.0),
                    argb_alpha(0xFF00_0000, if oled { 0.30 } else if dark { 0.38 } else { 0.14 }),
                )
                .blur_radius(px(18.0)),
                BoxShadow::new(
                    px(0.0),
                    px(2.0),
                    argb_alpha(0xFFFF_FFFF, if dark { 0.10 } else { 0.72 }),
                )
                .blur_radius(px(0.75))
                .inset(),
            ])
            .children(options.into_iter().enumerate().map(|(i, opt)| {
                let on_select = on_select.clone();
                let mut row = div()
                    .id(format!("{id}-opt-{i}"))
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(GestuRadius::SNUG))
                    .border_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .text_size(px(12.5))
                    .on_click(move |_, win, cx| on_select(i, win, cx));
                if opt.active {
                    row = row
                        .bg(linear_gradient(
                            180.0,
                            linear_color_stop(
                                argb_to_hsla(lighten_argb(
                                    palette.secondary_container,
                                    if dark { 0.10 } else { 0.20 },
                                )),
                                0.0,
                            ),
                            linear_color_stop(argb_to_hsla(palette.secondary_container), 1.0),
                        ))
                        .border_color(argb_alpha(palette.secondary, 0.48))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_secondary_container));
                } else {
                    let hover_bg = argb_to_hsla(palette.surface_container_highest);
                    let active_bg = argb_to_hsla(palette.surface_container_lowest);
                    row = row
                        .border_color(argb_alpha(palette.surface_container, 0.0))
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| s.bg(active_bg))
                        .text_color(argb_to_hsla(palette.on_background));
                }
                row.child(div().flex_1().min_w_0().truncate().child(opt.label))
                    .when(opt.active, |el| {
                        el.child(icon(
                            IconName::Check,
                            px(13.0),
                            argb_to_hsla(palette.on_secondary_container),
                        ))
                    })
            }));
        root = root.child(panel);
    }

    root
}

pub fn themed_input_box(palette: &GestuPalette, input: Input) -> Div {
    recessed_well(palette)
        .w_full()
        .min_w_0()
        .px(px(8.0))
        .py(px(2.0))
        .child(input.appearance(false).bordered(false))
}

pub fn themed_textarea_box(palette: &GestuPalette, area: Textarea) -> Div {
    recessed_well(palette)
        .w_full()
        .min_w_0()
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
    if trimmed.is_empty() || (!trimmed.starts_with("https://") && !trimmed.starts_with("http://")) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantize_clamps_to_range() {
        assert_eq!(quantize_slider_value(-5.0, 15.0, 720.0, 15.0), 15.0);
        assert_eq!(quantize_slider_value(5000.0, 15.0, 720.0, 15.0), 720.0);
        assert_eq!(quantize_slider_value(0.0, 0.6, 1.8, 0.05), 0.6);
        assert_eq!(quantize_slider_value(9.0, 0.75, 1.3, 0.05), 1.3);
    }

    #[test]
    fn quantize_rounds_to_nearest_step_from_min() {
        assert_eq!(quantize_slider_value(180.0, 15.0, 720.0, 15.0), 180.0);
        assert_eq!(quantize_slider_value(182.0, 15.0, 720.0, 15.0), 180.0);
        assert_eq!(quantize_slider_value(188.0, 15.0, 720.0, 15.0), 195.0);
        assert_eq!(quantize_slider_value(8.0, 0.0, 23.0, 1.0), 8.0);
        assert_eq!(quantize_slider_value(1.24, 0.6, 1.8, 0.05), 1.25);
        assert_eq!(quantize_slider_value(1.22, 0.6, 1.8, 0.05), 1.2);
        assert_eq!(quantize_slider_value(1.13, 0.75, 1.3, 0.05), 1.15);
    }

    #[test]
    fn quantize_step_edge_cases() {
        // Non-positive step: plain clamp, no rounding.
        assert_eq!(quantize_slider_value(1.234, 0.0, 2.0, 0.0), 1.234);
        assert_eq!(quantize_slider_value(1.234, 0.0, 2.0, -1.0), 1.234);
        // Non-finite raw falls back to min; inverted range still clamps sanely.
        assert_eq!(quantize_slider_value(f32::NAN, 15.0, 720.0, 15.0), 15.0);
        assert_eq!(
            quantize_slider_value(f32::INFINITY, 15.0, 720.0, 15.0),
            15.0
        );
        assert_eq!(quantize_slider_value(5.0, 10.0, 0.0, 1.0), 5.0);
    }

    #[test]
    fn fraction_value_round_trip() {
        for (min, max, step) in [(15.0, 720.0, 15.0), (0.0, 23.0, 1.0), (0.6, 1.8, 0.05)] {
            assert_eq!(slider_fraction_to_value(0.0, min, max, step), min);
            assert_eq!(slider_fraction_to_value(1.0, min, max, step), max);
            assert_eq!(slider_fraction_to_value(-1.0, min, max, step), min);
            assert_eq!(slider_fraction_to_value(2.0, min, max, step), max);
            let mid = quantize_slider_value((min + max) / 2.0, min, max, step);
            assert_eq!(
                slider_fraction_to_value(slider_value_fraction(mid, min, max), min, max, step),
                mid
            );
        }
        // Every former chip preset value is exactly reachable on its slider.
        for v in [0.6_f32, 0.8, 1.0, 1.25, 1.5, 1.8] {
            assert_eq!(quantize_slider_value(v, 0.6, 1.8, 0.05), v);
        }
        for v in [0.75_f32, 0.9, 1.0, 1.15, 1.3] {
            assert_eq!(quantize_slider_value(v, 0.75, 1.3, 0.05), v);
        }
        assert_eq!(slider_value_fraction(720.0, 15.0, 720.0), 1.0);
        assert_eq!(slider_value_fraction(15.0, 15.0, 720.0), 0.0);
    }

    #[test]
    fn drag_state_dedupes_emissions() {
        let drag = Arc::new(Mutex::new(SliderDragState::default()));
        // Seed a track x=100 width=400 => x=300 is the midpoint.
        lock_drag(&drag).track = Some((100.0, 400.0));
        let seen: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let on_change: Arc<dyn Fn(f32) + Send + Sync> =
            Arc::new(move |v| seen2.lock().unwrap().push(v));
        let mid = slider_value_at_x(&drag, 300.0, 0.0, 23.0, 1.0).unwrap();
        assert_eq!(mid, 12.0); // 11.5 rounds to 12
        assert!(slider_emit(&drag, mid, &on_change));
        assert!(!slider_emit(&drag, mid, &on_change)); // unchanged: deduped
        assert!(slider_emit(&drag, 13.0, &on_change));
        assert_eq!(*seen.lock().unwrap(), vec![12.0, 13.0]);
        // Out-of-track positions clamp to the ends.
        assert_eq!(slider_value_at_x(&drag, -50.0, 0.0, 23.0, 1.0), Some(0.0));
        assert_eq!(slider_value_at_x(&drag, 5000.0, 0.0, 23.0, 1.0), Some(23.0));
    }
}
