//! Gestu design system tokens and shared GPUI UI building blocks.
//!
//! Mirrors Android's `ui/tokens/*` and shared `ui/components/*` primitives so every
//! desktop screen (`chat`, `today`, `studio`, `stats`, `settings`, `activity`,
//! `onboarding`, `harness`, `sidebar`) speaks the same two-tone visual grammar:
//! - **Advisor / Gestu / On-switches / Primary CTA** = `primary` (Gold in Obsidian & Gold)
//! - **Seeker / User bubbles / Selected nav & rail / Live widget pill / Voice** = `secondary` / `secondary_container` (Frost)

#![allow(dead_code)]

use gpui_kit::assets::IconName;
use gpui_kit::{
    Div, ElementId, FontWeight, Hsla, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::icons::icon;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, parse_hex_argb};

/// Named corner radii ported from Android `GestuRadius.kt`.
pub struct GestuRadius;

impl GestuRadius {
    /// 6 px — small tag, badge, or inline chip.
    pub const SNUG: f32 = 6.0;
    /// 8 px — small card, dropdown row, or menu item.
    pub const SMALL: f32 = 8.0;
    /// 10 px — buttons, icon buttons, and compact controls.
    pub const CONTROL: f32 = 10.0;
    /// 12 px — filter chips, tool chips, and tags.
    pub const CHIP: f32 = 12.0;
    /// 16 px — cards and panels on a raised surface tier.
    pub const CARD: f32 = 16.0;
    /// 22 px — message bubble base corner radius.
    pub const BUBBLE: f32 = 22.0;
    /// 8 px — message bubble squared-off tail corner toward its speaker.
    pub const BUBBLE_TAIL: f32 = 8.0;
    /// 24 px — sheets and modal dialogs.
    pub const SHEET: f32 = 24.0;
    /// 32 px — composer dock pill radius.
    pub const COMPOSER: f32 = 32.0;
    /// Fully rounded capsule/pill at any height.
    pub const PILL: f32 = 999.0;
}

/// Named stroke widths ported from Android `GestuStroke.kt`.
pub struct GestuStroke;

impl GestuStroke {
    /// 0.5 px — hairline divider on a low-emphasis surface.
    pub const HAIRLINE: f32 = 0.5;
    /// 1.0 px — standard border on cards, fields, and chips.
    pub const THIN: f32 = 1.0;
    /// 1.5 px — focus / active selection ring.
    pub const FOCUS: f32 = 1.5;
    /// 2.0 px — vertical ledger rule along assistant replies.
    pub const LEDGER: f32 = 2.0;
}

/// Named spacing scale ported from Android `GestuSpacing.kt`.
pub struct GestuSpacing;

impl GestuSpacing {
    pub const NONE: f32 = 0.0;
    pub const XXS: f32 = 2.0;
    pub const TIGHT: f32 = 3.0;
    pub const XS: f32 = 4.0;
    pub const COMPACT: f32 = 6.0;
    pub const SM: f32 = 8.0;
    pub const CONTROL: f32 = 10.0;
    pub const MD: f32 = 12.0;
    pub const LG: f32 = 16.0;
    pub const XL: f32 = 20.0;
    pub const XXL: f32 = 24.0;
    pub const XXXL: f32 = 32.0;
    pub const HERO: f32 = 32.0;
    pub const HUGE: f32 = 40.0;
    pub const GIANT: f32 = 48.0;
}

/// Named type scale (px font sizes) ported from Android `GestuTypography.kt`.
/// S9a foundation: replace ad-hoc `text_size(px(..))` literals with these.
pub struct GestuTypeScale;

impl GestuTypeScale {
    /// 11 px — meta lines (date · model), count badges, key hints.
    pub const CAPTION: f32 = 11.0;
    /// 12 px — secondary text: previews, chips, meta, placeholders.
    pub const SMALL: f32 = 12.0;
    /// 13 px — body text: nav labels, conversation/card titles.
    pub const BODY: f32 = 13.0;
    /// 15 px — section headers.
    pub const TITLE: f32 = 15.0;
    /// 20 px — page/project headlines.
    pub const HEADLINE: f32 = 20.0;
}

/// Short alias matching the S9a spec name (`TypeScale::BODY`, …).
pub type TypeScale = GestuTypeScale;

/// WCAG-AA verified semantic status colors per canvas polarity (dark / light),
/// ported from Android `GestuSemantics.kt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GestuSemantics {
    pub status_ok: u32,
    pub status_ok_container: u32,
    pub on_status_ok_container: u32,
    pub status_warn: u32,
    pub on_status_warn: u32,
    pub status_warn_container: u32,
    pub on_status_warn_container: u32,
    pub status_info: u32,
    pub on_status_info: u32,
    pub status_info_container: u32,
    pub on_status_info_container: u32,
    pub disabled_content: u32,
    pub disabled_container: u32,
    pub overlay_scrim: u32,
}

impl GestuSemantics {
    pub const DARK: Self = Self {
        status_ok: 0xFF7B_C89C,
        status_ok_container: 0xFF1B_3A24,
        on_status_ok_container: 0xFFC8_E6C9,
        status_warn: 0xFFFF_D54F,
        on_status_warn: 0xFF2A_1E02,
        status_warn_container: 0xFF3D_2E0A,
        on_status_warn_container: 0xFFFF_E08D,
        status_info: 0xFF90_CAF9,
        on_status_info: 0xFF0D_2A45,
        status_info_container: 0xFF1E_3A5C,
        on_status_info_container: 0xFFD6_E9FF,
        disabled_content: 0xFFAE_B6BE,
        disabled_container: 0xFF2A_2F35,
        overlay_scrim: 0x9900_0000,
    };

    pub const LIGHT: Self = Self {
        status_ok: 0xFF1E_7B4F,
        status_ok_container: 0xFFD7_EEDB,
        on_status_ok_container: 0xFF0F_2613,
        status_warn: 0xFF5E_3D00,
        on_status_warn: 0xFFFF_F8E1,
        status_warn_container: 0xFFFF_ECB3,
        on_status_warn_container: 0xFF3D_2E00,
        status_info: 0xFF0B_3D8C,
        on_status_info: 0xFFFF_FFFF,
        status_info_container: 0xFFD6_E5FF,
        on_status_info_container: 0xFF0D_2A45,
        disabled_content: 0xFF3F_444A,
        disabled_container: 0xFFE0_E2E5,
        overlay_scrim: 0x5200_0000,
    };

    pub fn for_palette(palette: &GestuPalette) -> Self {
        if palette.dark || palette.is_oled() {
            Self::DARK
        } else {
            Self::LIGHT
        }
    }
}

/// 6-stop data visualization series palette derived from the active realm + AA-verified coral/violet.
pub struct GestuDataPalette;

impl GestuDataPalette {
    pub const CORAL_DARK: u32 = 0xFFF2_937E;
    pub const VIOLET_DARK: u32 = 0xFFB8_A2F5;
    pub const CORAL_LIGHT: u32 = 0xFFB4_462F;
    pub const VIOLET_LIGHT: u32 = 0xFF6A_4FC4;

    pub fn series(palette: &GestuPalette) -> [u32; 6] {
        let (coral, violet) = if palette.dark {
            (Self::CORAL_DARK, Self::VIOLET_DARK)
        } else {
            (Self::CORAL_LIGHT, Self::VIOLET_LIGHT)
        };
        [
            palette.primary,
            palette.secondary,
            palette.tertiary,
            coral,
            violet,
            palette.error,
        ]
    }

    pub fn series_hsla(palette: &GestuPalette) -> [Hsla; 6] {
        Self::series(palette).map(argb_to_hsla)
    }
}

/// Realm-derived conversation folder color roles (replaces hardcoded hex swatches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestuFolderColor {
    Primary,
    Secondary,
    Tertiary,
    StatusOk,
    StatusWarn,
    Error,
}

impl GestuFolderColor {
    pub const ALL: &'static [Self] = &[
        Self::Primary,
        Self::Secondary,
        Self::Tertiary,
        Self::StatusOk,
        Self::StatusWarn,
        Self::Error,
    ];

    pub const fn storage_key(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::Tertiary => "tertiary",
            Self::StatusOk => "status_ok",
            Self::StatusWarn => "status_warn",
            Self::Error => "error",
        }
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }

    /// Parses a stored semantic key (or legacy `FOLDER_PALETTE` hex string) into a realm-aware role.
    pub fn from_storage(stored: &str) -> Option<Self> {
        match stored.trim().to_ascii_lowercase().as_str() {
            "primary" | "primary_container" | "#e8c879" => Some(Self::Primary),
            "secondary" | "secondary_container" | "#64b2ff" => Some(Self::Secondary),
            "tertiary" | "tertiary_container" | "#db9bff" => Some(Self::Tertiary),
            "status_ok" | "#7ce8b4" => Some(Self::StatusOk),
            "status_warn" | "#ff9f5a" => Some(Self::StatusWarn),
            "error" | "error_container" | "#f58b96" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn resolve_argb(self, palette: &GestuPalette) -> u32 {
        let sem = GestuSemantics::for_palette(palette);
        match self {
            Self::Primary => palette.primary,
            Self::Secondary => palette.secondary,
            Self::Tertiary => palette.tertiary,
            Self::StatusOk => sem.status_ok,
            Self::StatusWarn => sem.status_warn,
            Self::Error => palette.error,
        }
    }

    pub fn resolve_hsla(self, palette: &GestuPalette) -> Hsla {
        argb_to_hsla(self.resolve_argb(palette))
    }

    /// Resolves any stored `ConversationFolder.color_hex` into an ARGB value in the active realm.
    /// Known semantic keys and legacy palette hexes adapt dynamically; unknown custom hexes parse cleanly.
    pub fn resolve_for_stored(stored: &str, palette: &GestuPalette) -> u32 {
        if let Some(role) = Self::from_storage(stored) {
            role.resolve_argb(palette)
        } else {
            parse_hex_argb(stored).unwrap_or(palette.primary)
        }
    }
}

// ---------------------------------------------------------------------------
// Shared GPUI Building-Block Helpers
// ---------------------------------------------------------------------------

/// 2 px pill-rounded gold-to-frost accent rule sitting beneath page headings & wordmarks.
/// Mirrors Android's `GestuAccentRule`.
pub fn accent_rule(palette: &GestuPalette, width_px: f32) -> Div {
    let w = width_px.max(12.0);
    let seg1 = (w * 0.56).round();
    let seg2 = (w * 0.28).round();
    let seg3 = (w - seg1 - seg2).max(2.0);
    div()
        .w(px(w))
        .h(px(GestuStroke::LEDGER))
        .rounded(px(GestuRadius::PILL))
        .overflow_hidden()
        .flex()
        .flex_row()
        .child(div().w(px(seg1)).h_full().bg(argb_to_hsla(palette.primary)))
        .child(
            div()
                .w(px(seg2))
                .h_full()
                .bg(argb_alpha(palette.primary, 0.48)),
        )
        .child(
            div()
                .w(px(seg3))
                .h_full()
                .bg(argb_alpha(palette.secondary, 0.26)),
        )
}

/// 1 px top/bottom bar hairline: full-width `primary@14%` line with a centered `primary@55%`
/// highlight strip, mirroring Android's `GestuBarHairline`.
pub fn bar_hairline(palette: &GestuPalette) -> Div {
    div()
        .w_full()
        .h(px(1.0))
        .bg(argb_alpha(palette.primary, 0.14))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(120.0))
                .h_full()
                .bg(argb_alpha(palette.primary, 0.55)),
        )
}

/// 36×36 px rounded-11 px icon tile (`primary@10%` fill, `1px` `primary@20%` border,
/// centered 17 px Lucide icon), mirroring Android's `SettingsRowIcon`.
pub fn row_icon_tile(palette: &GestuPalette, name: IconName) -> Div {
    div()
        .w(px(36.0))
        .h(px(36.0))
        .flex_shrink_0()
        .rounded(px(11.0))
        .bg(argb_alpha(palette.primary, 0.10))
        .border_1()
        .border_color(argb_alpha(palette.primary, 0.20))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name, px(17.0), argb_to_hsla(palette.primary)))
}

/// Real 50×30 px pill switch with a 24×24 px circular knob:
/// - **On**: `primary` track + bright `on_primary` / light knob on the right with subtle check icon.
/// - **Off**: `surface_container_highest` track + `1px` `outline_variant` border + muted knob on the left.
pub fn pill_switch(
    id: impl Into<ElementId>,
    checked: bool,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    let track_bg = if checked {
        argb_to_hsla(palette.primary)
    } else {
        argb_to_hsla(palette.surface_container_highest)
    };
    let track_border = if checked {
        argb_alpha(palette.primary, 0.85)
    } else {
        argb_to_hsla(palette.outline_variant)
    };
    let knob_bg = if checked {
        argb_to_hsla(palette.on_primary)
    } else {
        argb_to_hsla(palette.on_surface_variant)
    };

    div()
        .id(id)
        .cursor_pointer()
        .w(px(50.0))
        .h(px(30.0))
        .flex_shrink_0()
        .rounded(px(GestuRadius::PILL))
        .bg(track_bg)
        .border_1()
        .border_color(track_border)
        .px(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .when(checked, |d| d.justify_end())
        .when(!checked, |d| d.justify_start())
        .hover(|s| s.opacity(0.92))
        .on_click(move |_, window, app| {
            on_toggle(window, app);
        })
        .child(
            div()
                .w(px(24.0))
                .h(px(24.0))
                .rounded(px(GestuRadius::PILL))
                .bg(knob_bg)
                .flex()
                .items_center()
                .justify_center()
                .when(checked, |k| {
                    k.child(icon(
                        IconName::Check,
                        px(12.5),
                        argb_to_hsla(palette.primary),
                    ))
                }),
        )
}

/// Editorial Cinzel 28 px Bold page header + subtitle + 56×2 px gold accent rule.
pub fn page_header(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    palette: &GestuPalette,
) -> Div {
    let subtitle_str: SharedString = subtitle.into();
    div()
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::COMPACT))
        .child(
            div()
                .font_family("Cinzel")
                .text_size(px(28.0))
                .line_height(px(34.0))
                .font_weight(FontWeight::BOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(title.into()),
        )
        .when(!subtitle_str.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(13.5))
                    .line_height(px(20.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(subtitle_str),
            )
        })
        .child(
            div()
                .pt(px(GestuSpacing::XS))
                .child(accent_rule(palette, 56.0)),
        )
}

/// Styled 16 px raised card container (`surface_container_low` + `1px` `outline_variant`;
/// transparent fill on OLED black canvases).
pub fn card_plate(palette: &GestuPalette) -> Div {
    let mut card = div()
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(argb_to_hsla(palette.outline_variant));
    if !palette.is_oled() {
        card = card.bg(argb_to_hsla(palette.surface_container_low));
    }
    card
}

/// Pro-glow card plate (`primary@40%` border + subtle warm gold tint) used sparingly for
/// Pro highlights, Adaptive Whiteboard hero, and plan comparisons.
pub fn pro_glow_card_plate(palette: &GestuPalette) -> Div {
    let base = div()
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(argb_alpha(
            palette.primary,
            if palette.is_oled() { 0.55 } else { 0.40 },
        ))
        .bg(argb_alpha(
            palette.primary,
            if palette.is_oled() { 0.07 } else { 0.05 },
        ));
    base
}

/// Reusable Pro-gated locked feature card (`16px` plate, lock icon tile, gold `PRO` badge,
/// clear explanation, reassuring free-tier note, and single primary pill CTA).
pub fn locked_feature_panel(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    free_note: Option<&str>,
    cta_label: impl Into<SharedString>,
    palette: &GestuPalette,
    on_cta: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> Div {
    let free_note_owned = free_note.map(str::to_string);
    card_plate(palette)
        .w_full()
        .p(px(GestuSpacing::LG))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::MD))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GestuSpacing::MD))
                .child(row_icon_tile(palette, IconName::Lock))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(title.into()),
                        )
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(GestuRadius::SNUG))
                                .bg(argb_to_hsla(palette.primary_container))
                                .border_1()
                                .border_color(argb_alpha(palette.primary, 0.35))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child("PRO"),
                        ),
                ),
        )
        .child(
            div()
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(body.into()),
        )
        .when_some(free_note_owned, |el, note| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(17.0))
                    .text_color(argb_alpha(palette.on_surface_variant, 0.85))
                    .child(note),
            )
        })
        .child(
            div().flex().flex_row().items_center().child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .px(px(GestuSpacing::LG))
                    .py(px(GestuSpacing::SM))
                    .rounded(px(GestuRadius::PILL))
                    .bg(argb_to_hsla(palette.primary))
                    .hover(|s| s.opacity(0.90))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_primary))
                    .on_click(move |_, window, app| {
                        on_cta(window, app);
                    })
                    .child(cta_label.into()),
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK_PALETTE, LIGHT_PALETTE};

    fn rel_lum(argb: u32) -> f64 {
        let chan = |shift: u32| -> f64 {
            let srgb = (((argb >> shift) & 0xFF) as f64) / 255.0;
            if srgb <= 0.03928 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * chan(16) + 0.7152 * chan(8) + 0.0722 * chan(0)
    }

    fn ratio(a: u32, b: u32) -> f64 {
        let l1 = rel_lum(a);
        let l2 = rel_lum(b);
        (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
    }

    #[test]
    fn semantics_pairs_meet_wcag_aa() {
        for sem in [GestuSemantics::DARK, GestuSemantics::LIGHT] {
            assert!(ratio(sem.on_status_ok_container, sem.status_ok_container) >= 4.5);
            assert!(ratio(sem.on_status_warn, sem.status_warn) >= 4.5);
            assert!(ratio(sem.on_status_warn_container, sem.status_warn_container) >= 4.5);
            assert!(ratio(sem.on_status_info, sem.status_info) >= 4.5);
            assert!(ratio(sem.on_status_info_container, sem.status_info_container) >= 4.5);
            assert!(ratio(sem.disabled_content, sem.disabled_container) >= 4.5);
        }
        assert_eq!(
            GestuSemantics::for_palette(&DARK_PALETTE),
            GestuSemantics::DARK
        );
        assert_eq!(
            GestuSemantics::for_palette(&LIGHT_PALETTE),
            GestuSemantics::LIGHT
        );
    }

    #[test]
    fn type_scale_values_exact_and_monotonic() {
        assert_eq!(GestuTypeScale::CAPTION, 11.0);
        assert_eq!(GestuTypeScale::SMALL, 12.0);
        assert_eq!(GestuTypeScale::BODY, 13.0);
        assert_eq!(GestuTypeScale::TITLE, 15.0);
        assert_eq!(GestuTypeScale::HEADLINE, 20.0);
        // Spec alias resolves to the same scale.
        assert_eq!(TypeScale::BODY, GestuTypeScale::BODY);
        assert!(
            GestuTypeScale::CAPTION < GestuTypeScale::SMALL
                && GestuTypeScale::SMALL < GestuTypeScale::BODY
                && GestuTypeScale::BODY < GestuTypeScale::TITLE
                && GestuTypeScale::TITLE < GestuTypeScale::HEADLINE
        );
    }

    #[test]
    fn data_palette_and_folder_colors_adapt_to_realm() {
        let dark_series = GestuDataPalette::series(&DARK_PALETTE);
        let light_series = GestuDataPalette::series(&LIGHT_PALETTE);
        assert_eq!(dark_series.len(), 6);
        assert_ne!(dark_series[0], light_series[0]);
        assert_ne!(dark_series[3], light_series[3]);

        for (i, role) in GestuFolderColor::ALL.iter().enumerate() {
            assert_eq!(GestuFolderColor::from_index(i), *role);
            assert_eq!(
                GestuFolderColor::from_storage(role.storage_key()),
                Some(*role)
            );
            assert_ne!(role.resolve_argb(&DARK_PALETTE), 0);
            assert_ne!(role.resolve_argb(&LIGHT_PALETTE), 0);
        }
        // Legacy hex compatibility
        assert_eq!(
            GestuFolderColor::from_storage("#64B2FF"),
            Some(GestuFolderColor::Secondary)
        );
        assert_eq!(
            GestuFolderColor::resolve_for_stored("#64B2FF", &LIGHT_PALETTE),
            LIGHT_PALETTE.secondary
        );
    }
}
