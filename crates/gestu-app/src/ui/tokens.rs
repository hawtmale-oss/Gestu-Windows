//! Gestu design system tokens and shared GPUI UI building blocks.
//!
//! Mirrors Android's `ui/tokens/*` and forged-metal / embossed material formulas
//! (`EmbossedSettingsButton`, `HorizonPlate`, `SettingsToggle`, `DuiControls`, `GestuAccents`)
//! onto GPUI's native HLSL outer + inset `BoxShadow` pipeline and 2-stop `linear_gradient`,
//! extended for desktop with hover lift, pressed bevel inversion, and focus-visible rims.
//!
//! Two-tone visual grammar enforced across all 17 realms + 7 canvases + Custom 3-Color themes:
//! - **Advisor / Gestu / On-switches / Primary CTA** = `primary` (Gold in Obsidian & Gold)
//! - **Seeker / User bubbles / Selected nav & rail / Selected chips & checkboxes** = `secondary` / `secondary_container` (Frost)

#![allow(dead_code)]

use gpui_kit::assets::IconName;
use gpui_kit::{
    Background, BoxShadow, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, StyleRefinement, Styled,
    Window, div, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
};

use crate::icons::icon;
use crate::theme::{
    GestuPalette, argb_alpha, argb_to_hsla, darken_argb, hairline, is_argb_dark, lerp_argb,
    lighten_argb, parse_hex_argb,
};

/// Named corner radii ported from Android `GestuRadius.kt`.
pub struct GestuRadius;

impl GestuRadius {
    /// 6 px — small tag, badge, keycap, or checkbox.
    pub const SNUG: f32 = 6.0;
    /// 8 px — small card, dropdown row, or menu item.
    pub const SMALL: f32 = 8.0;
    /// 10 px — buttons, icon buttons, and compact controls.
    pub const CONTROL: f32 = 10.0;
    /// 12 px — filter chips, tool chips, callouts, and tags.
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
// Internal Lighting & Embossed Material Engine (100% Palette-Derived)
// ---------------------------------------------------------------------------

#[inline]
fn specular_light(alpha: f32) -> Hsla {
    argb_alpha(0xFFFF_FFFF, alpha)
}

#[inline]
fn shadow_ink(alpha: f32) -> Hsla {
    argb_alpha(0xFF00_0000, alpha)
}

#[inline]
fn vertical_gradient(top: Hsla, bottom: Hsla) -> Background {
    linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bottom, 1.0),
    )
}

#[inline]
fn horizontal_gradient(left: Hsla, right: Hsla) -> Background {
    linear_gradient(
        90.0,
        linear_color_stop(left, 0.0),
        linear_color_stop(right, 1.0),
    )
}

/// Top inner specular catch-light positioned cleanly inside a `1px` border.
/// GPUI paints borders over the outermost `1px` perimeter AFTER inset shadows, so `offset_y = 2.0`
/// puts a crisp `1px` specular lip immediately below the top rim without being occluded.
#[inline]
fn inset_top_specular(color: Hsla, blur: f32) -> BoxShadow {
    BoxShadow::new(px(0.0), px(2.0), color)
        .blur_radius(px(blur))
        .inset()
}

/// Bottom inner bevel shade positioned cleanly inside a `1px` border.
#[inline]
fn inset_bottom_bevel(color: Hsla, blur: f32) -> BoxShadow {
    BoxShadow::new(px(0.0), px(-2.25), color)
        .blur_radius(px(blur))
        .inset()
}

/// Inverted top inner recess shadow used on `.active()` pressed states (`HorizonPlate` inversion)
/// and recessed wells.
#[inline]
fn inset_top_recess(alpha: f32, blur: f32) -> BoxShadow {
    BoxShadow::new(px(0.0), px(2.5), shadow_ink(alpha))
        .blur_radius(px(blur))
        .inset()
}

/// Visual role for Gestu's tactile embossed button & control family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbossedVariant {
    /// Primary realm metal (`primary` — Gold in Obsidian & Gold).
    Primary,
    /// Secondary frost/selection metal (`secondary_container` + `secondary` rim).
    Tonal,
    /// Machined slate (dark), crisp porcelain (light), or high-contrast rimmed iron (OLED).
    Neutral,
    /// Destructive / danger action derived from `palette.error`.
    Danger,
    /// Quiet transparent rest state that lifts into a subtle embossed plate on hover and recesses on press.
    Ghost,
}

#[derive(Clone, Debug)]
struct EmbossedState {
    bg: Background,
    top_argb: u32,
    bottom_argb: u32,
    border: Hsla,
    shadows: Vec<BoxShadow>,
}

#[derive(Clone, Debug)]
struct EmbossedMaterial {
    rest: EmbossedState,
    hover: EmbossedState,
    active: EmbossedState,
    fg: Hsla,
    hover_fg: Option<Hsla>,
}

fn embossed_material(variant: EmbossedVariant, palette: &GestuPalette) -> EmbossedMaterial {
    let dark = palette.dark;
    let oled = palette.is_oled();

    match variant {
        EmbossedVariant::Primary => {
            let rest_top = lighten_argb(palette.primary, if dark { 0.14 } else { 0.10 });
            let rest_bot = darken_argb(palette.primary, if dark { 0.16 } else { 0.14 });
            let hover_top = lighten_argb(palette.primary, if dark { 0.20 } else { 0.16 });
            let hover_bot = darken_argb(palette.primary, if dark { 0.11 } else { 0.10 });
            let active_top = darken_argb(palette.primary, 0.13);
            let active_bot = darken_argb(palette.primary, 0.22);

            let spec_tint = lighten_argb(palette.primary, 0.80);
            let spec_alpha = if oled {
                0.42
            } else if dark {
                0.34
            } else {
                0.44
            };
            let rest_border = if oled {
                argb_to_hsla(lighten_argb(palette.primary, 0.14))
            } else if dark {
                argb_alpha(darken_argb(palette.primary, 0.24), 0.92)
            } else {
                argb_to_hsla(darken_argb(palette.primary, 0.22))
            };
            let hover_border = argb_to_hsla(lighten_argb(palette.primary, if dark { 0.22 } else { 0.08 }));
            let active_border = argb_to_hsla(darken_argb(palette.primary, 0.30));

            let rest_outer = if oled {
                BoxShadow::new(px(0.0), px(1.5), argb_alpha(palette.primary, 0.20))
                    .blur_radius(px(6.0))
            } else {
                BoxShadow::new(px(0.0), px(2.0), shadow_ink(if dark { 0.34 } else { 0.15 }))
                    .blur_radius(px(6.0))
            };
            let hover_outer = if oled {
                BoxShadow::new(px(0.0), px(2.0), argb_alpha(palette.primary, 0.28))
                    .blur_radius(px(8.0))
            } else {
                BoxShadow::new(px(0.0), px(2.5), shadow_ink(if dark { 0.40 } else { 0.19 }))
                    .blur_radius(px(7.5))
            };

            EmbossedMaterial {
                rest: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(rest_top), argb_to_hsla(rest_bot)),
                    top_argb: rest_top,
                    bottom_argb: rest_bot,
                    border: rest_border,
                    shadows: vec![
                        rest_outer,
                        inset_top_specular(argb_alpha(spec_tint, spec_alpha), 0.75),
                        inset_bottom_bevel(shadow_ink(0.26), 1.0),
                    ],
                },
                hover: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(hover_top), argb_to_hsla(hover_bot)),
                    top_argb: hover_top,
                    bottom_argb: hover_bot,
                    border: hover_border,
                    shadows: vec![
                        hover_outer,
                        inset_top_specular(
                            argb_alpha(spec_tint, (spec_alpha + 0.08).min(0.95)),
                            0.75,
                        ),
                        inset_bottom_bevel(shadow_ink(0.24), 1.0),
                    ],
                },
                active: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(active_top), argb_to_hsla(active_bot)),
                    top_argb: active_top,
                    bottom_argb: active_bot,
                    border: active_border,
                    shadows: vec![
                        BoxShadow::new(px(0.0), px(0.5), shadow_ink(0.18)).blur_radius(px(1.0)),
                        inset_top_recess(if dark { 0.42 } else { 0.28 }, 2.5),
                        inset_bottom_bevel(specular_light(if dark { 0.10 } else { 0.25 }), 0.5),
                    ],
                },
                fg: argb_to_hsla(palette.on_primary),
                hover_fg: None,
            }
        }
        EmbossedVariant::Tonal => {
            let rest_top = lighten_argb(palette.secondary_container, if dark { 0.11 } else { 0.24 });
            let rest_bot = darken_argb(palette.secondary_container, if dark { 0.16 } else { 0.06 });
            let hover_top = lighten_argb(palette.secondary_container, if dark { 0.17 } else { 0.32 });
            let hover_bot = darken_argb(palette.secondary_container, if dark { 0.10 } else { 0.03 });
            let active_top = darken_argb(palette.secondary_container, 0.13);
            let active_bot = darken_argb(palette.secondary_container, 0.20);

            let spec_tint = lighten_argb(palette.secondary, 0.78);
            let spec_alpha = if oled {
                0.32
            } else if dark {
                0.24
            } else {
                0.72
            };
            let rest_border = argb_alpha(
                palette.secondary,
                if oled { 0.68 } else if dark { 0.54 } else { 0.52 },
            );
            let hover_border = argb_alpha(palette.secondary, if oled { 0.86 } else { 0.74 });
            let active_border = argb_alpha(palette.secondary, 0.62);

            let rest_outer = if oled {
                BoxShadow::new(px(0.0), px(1.0), argb_alpha(palette.secondary, 0.16))
                    .blur_radius(px(5.0))
            } else {
                BoxShadow::new(px(0.0), px(1.5), shadow_ink(if dark { 0.28 } else { 0.10 }))
                    .blur_radius(px(4.5))
            };
            let hover_outer = if oled {
                BoxShadow::new(px(0.0), px(2.0), argb_alpha(palette.secondary, 0.24))
                    .blur_radius(px(7.0))
            } else {
                BoxShadow::new(px(0.0), px(2.5), shadow_ink(if dark { 0.34 } else { 0.14 }))
                    .blur_radius(px(7.0))
            };

            EmbossedMaterial {
                rest: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(rest_top), argb_to_hsla(rest_bot)),
                    top_argb: rest_top,
                    bottom_argb: rest_bot,
                    border: rest_border,
                    shadows: vec![
                        rest_outer,
                        inset_top_specular(argb_alpha(spec_tint, spec_alpha), 0.75),
                        inset_bottom_bevel(shadow_ink(if dark { 0.28 } else { 0.10 }), 1.0),
                    ],
                },
                hover: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(hover_top), argb_to_hsla(hover_bot)),
                    top_argb: hover_top,
                    bottom_argb: hover_bot,
                    border: hover_border,
                    shadows: vec![
                        hover_outer,
                        inset_top_specular(
                            argb_alpha(spec_tint, (spec_alpha + 0.08).min(0.95)),
                            0.75,
                        ),
                        inset_bottom_bevel(shadow_ink(if dark { 0.26 } else { 0.10 }), 1.0),
                    ],
                },
                active: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(active_top), argb_to_hsla(active_bot)),
                    top_argb: active_top,
                    bottom_argb: active_bot,
                    border: active_border,
                    shadows: vec![
                        BoxShadow::new(px(0.0), px(0.5), shadow_ink(0.18)).blur_radius(px(1.0)),
                        inset_top_recess(if dark { 0.42 } else { 0.20 }, 2.5),
                        inset_bottom_bevel(specular_light(if dark { 0.08 } else { 0.45 }), 0.5),
                    ],
                },
                fg: argb_to_hsla(palette.on_secondary_container),
                hover_fg: None,
            }
        }
        EmbossedVariant::Neutral => {
            let (rest_top, rest_bot) = if oled {
                (
                    lighten_argb(palette.surface_container_high, 0.06),
                    palette.surface_container_low,
                )
            } else if dark {
                (
                    lighten_argb(palette.surface_container_highest, 0.07),
                    palette.surface_container,
                )
            } else {
                (
                    lighten_argb(palette.surface_bright, 0.45),
                    palette.surface_container_high,
                )
            };
            let (hover_top, hover_bot) = if oled {
                (
                    lighten_argb(palette.surface_container_high, 0.12),
                    palette.surface_container,
                )
            } else if dark {
                (
                    lighten_argb(palette.surface_container_highest, 0.13),
                    palette.surface_container_high,
                )
            } else {
                (
                    lighten_argb(palette.surface_bright, 0.62),
                    palette.surface_container,
                )
            };
            let (active_top, active_bot) = if dark {
                (
                    darken_argb(palette.surface_container, 0.13),
                    darken_argb(palette.surface_container, 0.20),
                )
            } else {
                (
                    darken_argb(palette.surface_container_high, 0.09),
                    darken_argb(palette.surface_container_high, 0.14),
                )
            };

            let spec_alpha = if oled {
                0.24
            } else if dark {
                0.18
            } else {
                0.85
            };
            let rest_border = if oled {
                argb_to_hsla(lighten_argb(palette.outline_variant, 0.20))
            } else if dark {
                argb_to_hsla(lighten_argb(palette.outline_variant, 0.08))
            } else {
                argb_to_hsla(palette.outline_variant)
            };
            let hover_border = argb_to_hsla(lerp_argb(
                palette.outline_variant,
                palette.primary,
                if oled { 0.46 } else { 0.38 },
            ));
            let active_border = argb_to_hsla(palette.outline_variant);

            let rest_outer = if oled {
                BoxShadow::new(px(0.0), px(1.0), shadow_ink(0.18)).blur_radius(px(2.0))
            } else {
                BoxShadow::new(px(0.0), px(1.5), shadow_ink(if dark { 0.28 } else { 0.10 }))
                    .blur_radius(px(4.5))
            };
            let hover_outer = if oled {
                BoxShadow::new(px(0.0), px(1.5), argb_alpha(palette.primary, 0.14))
                    .blur_radius(px(6.0))
            } else {
                BoxShadow::new(px(0.0), px(2.5), shadow_ink(if dark { 0.36 } else { 0.14 }))
                    .blur_radius(px(7.0))
            };

            EmbossedMaterial {
                rest: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(rest_top), argb_to_hsla(rest_bot)),
                    top_argb: rest_top,
                    bottom_argb: rest_bot,
                    border: rest_border,
                    shadows: vec![
                        rest_outer,
                        inset_top_specular(specular_light(spec_alpha), 0.75),
                        inset_bottom_bevel(shadow_ink(if dark { 0.42 } else { 0.14 }), 1.0),
                    ],
                },
                hover: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(hover_top), argb_to_hsla(hover_bot)),
                    top_argb: hover_top,
                    bottom_argb: hover_bot,
                    border: hover_border,
                    shadows: vec![
                        hover_outer,
                        inset_top_specular(specular_light((spec_alpha + 0.08).min(0.95)), 0.75),
                        inset_bottom_bevel(shadow_ink(if dark { 0.40 } else { 0.14 }), 1.0),
                    ],
                },
                active: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(active_top), argb_to_hsla(active_bot)),
                    top_argb: active_top,
                    bottom_argb: active_bot,
                    border: active_border,
                    shadows: vec![
                        BoxShadow::new(px(0.0), px(0.5), shadow_ink(0.18)).blur_radius(px(1.0)),
                        inset_top_recess(if dark { 0.44 } else { 0.22 }, 2.5),
                        inset_bottom_bevel(specular_light(if dark { 0.06 } else { 0.50 }), 0.5),
                    ],
                },
                fg: argb_to_hsla(palette.on_background),
                hover_fg: None,
            }
        }
        EmbossedVariant::Danger => {
            let rest_top = lighten_argb(palette.error, 0.12);
            let rest_bot = darken_argb(palette.error, 0.16);
            let hover_top = lighten_argb(palette.error, 0.18);
            let hover_bot = darken_argb(palette.error, 0.11);
            let active_top = darken_argb(palette.error, 0.13);
            let active_bot = darken_argb(palette.error, 0.22);

            let spec_tint = lighten_argb(palette.error, 0.80);
            let spec_alpha = if oled {
                0.38
            } else if dark {
                0.30
            } else {
                0.42
            };
            let rest_border = argb_alpha(palette.error, if oled { 0.82 } else { 0.68 });
            let hover_border = argb_alpha(lighten_argb(palette.error, 0.16), 0.90);
            let active_border = argb_to_hsla(darken_argb(palette.error, 0.25));

            let rest_outer = if oled {
                BoxShadow::new(px(0.0), px(1.5), argb_alpha(palette.error, 0.20))
                    .blur_radius(px(6.0))
            } else {
                BoxShadow::new(px(0.0), px(2.0), shadow_ink(if dark { 0.34 } else { 0.15 }))
                    .blur_radius(px(6.0))
            };
            let hover_outer = if oled {
                BoxShadow::new(px(0.0), px(2.0), argb_alpha(palette.error, 0.28))
                    .blur_radius(px(8.0))
            } else {
                BoxShadow::new(px(0.0), px(2.5), shadow_ink(if dark { 0.40 } else { 0.19 }))
                    .blur_radius(px(7.5))
            };

            EmbossedMaterial {
                rest: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(rest_top), argb_to_hsla(rest_bot)),
                    top_argb: rest_top,
                    bottom_argb: rest_bot,
                    border: rest_border,
                    shadows: vec![
                        rest_outer,
                        inset_top_specular(argb_alpha(spec_tint, spec_alpha), 0.75),
                        inset_bottom_bevel(shadow_ink(0.28), 1.0),
                    ],
                },
                hover: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(hover_top), argb_to_hsla(hover_bot)),
                    top_argb: hover_top,
                    bottom_argb: hover_bot,
                    border: hover_border,
                    shadows: vec![
                        hover_outer,
                        inset_top_specular(
                            argb_alpha(spec_tint, (spec_alpha + 0.08).min(0.95)),
                            0.75,
                        ),
                        inset_bottom_bevel(shadow_ink(0.26), 1.0),
                    ],
                },
                active: EmbossedState {
                    bg: vertical_gradient(argb_to_hsla(active_top), argb_to_hsla(active_bot)),
                    top_argb: active_top,
                    bottom_argb: active_bot,
                    border: active_border,
                    shadows: vec![
                        BoxShadow::new(px(0.0), px(0.5), shadow_ink(0.18)).blur_radius(px(1.0)),
                        inset_top_recess(if dark { 0.42 } else { 0.28 }, 2.5),
                        inset_bottom_bevel(specular_light(0.10), 0.5),
                    ],
                },
                fg: argb_to_hsla(palette.on_error),
                hover_fg: None,
            }
        }
        EmbossedVariant::Ghost => {
            let hover_top = if dark {
                lighten_argb(palette.surface_container_high, 0.06)
            } else {
                lighten_argb(palette.surface_bright, 0.35)
            };
            let hover_bot = if dark {
                palette.surface_container
            } else {
                palette.surface_container_high
            };
            let active_top = palette.surface_container_lowest;
            let active_bot = if dark {
                darken_argb(palette.surface_container_low, 0.12)
            } else {
                darken_argb(palette.surface_container_high, 0.08)
            };

            let transparent = argb_alpha(palette.surface_container, 0.0);
            let hover_alpha = if dark { 0.88 } else { 0.90 };

            EmbossedMaterial {
                rest: EmbossedState {
                    bg: transparent.into(),
                    top_argb: palette.surface_container,
                    bottom_argb: palette.surface_container,
                    border: transparent,
                    shadows: Vec::new(),
                },
                hover: EmbossedState {
                    bg: vertical_gradient(
                        argb_alpha(hover_top, hover_alpha),
                        argb_alpha(hover_bot, hover_alpha),
                    ),
                    top_argb: hover_top,
                    bottom_argb: hover_bot,
                    border: argb_alpha(palette.outline_variant, if oled { 0.85 } else { 0.72 }),
                    shadows: vec![
                        inset_top_specular(specular_light(if dark { 0.14 } else { 0.70 }), 0.75),
                        inset_bottom_bevel(shadow_ink(if dark { 0.26 } else { 0.09 }), 1.0),
                    ],
                },
                active: EmbossedState {
                    bg: vertical_gradient(
                        argb_alpha(active_top, 0.92),
                        argb_alpha(active_bot, 0.92),
                    ),
                    top_argb: active_top,
                    bottom_argb: active_bot,
                    border: argb_alpha(palette.outline_variant, 0.85),
                    shadows: vec![inset_top_recess(if dark { 0.40 } else { 0.18 }, 2.5)],
                },
                fg: argb_to_hsla(palette.on_surface_variant),
                hover_fg: Some(argb_to_hsla(palette.on_background)),
            }
        }
    }
}

/// Foreground (text & icon) color matching an [`EmbossedVariant`] in rest/disabled state.
pub fn embossed_foreground(
    variant: EmbossedVariant,
    palette: &GestuPalette,
    disabled: bool,
) -> Hsla {
    if disabled {
        return argb_to_hsla(GestuSemantics::for_palette(palette).disabled_content);
    }
    match variant {
        EmbossedVariant::Primary => argb_to_hsla(palette.on_primary),
        EmbossedVariant::Tonal => argb_to_hsla(palette.on_secondary_container),
        EmbossedVariant::Neutral => argb_to_hsla(palette.on_background),
        EmbossedVariant::Danger => argb_to_hsla(palette.on_error),
        EmbossedVariant::Ghost => argb_to_hsla(palette.on_surface_variant),
    }
}

/// Applies the static rest (or disabled) embossed material to any [`Styled`] element (`Div`,
/// `Stateful<Div>`, etc.) without attaching `.hover()` or `.active()`.
/// Use this when you need to compose a custom `.hover()` refinement via [`style_embossed_hover`].
pub fn apply_embossed_rest<E: Styled>(
    el: E,
    variant: EmbossedVariant,
    palette: &GestuPalette,
    disabled: bool,
) -> E {
    if disabled {
        let sem = GestuSemantics::for_palette(palette);
        return el
            .border_1()
            .border_color(argb_to_hsla(palette.outline_variant))
            .bg(argb_alpha(palette.surface_container_high, 0.60))
            .text_color(argb_to_hsla(sem.disabled_content));
    }
    let mat = embossed_material(variant, palette);
    el.border_1()
        .border_color(mat.rest.border)
        .bg(mat.rest.bg)
        .shadow(mat.rest.shadows)
        .text_color(mat.fg)
}

/// Refines a [`StyleRefinement`] with the embossed desktop hover state (brightened top gradient
/// stop, lifted specular lip, tinted metallic rim, elevated outer shadow).
/// Safe to combine with caller-specific hover properties inside a single `.hover(|s| ...)` closure.
pub fn style_embossed_hover(
    mut style: StyleRefinement,
    variant: EmbossedVariant,
    palette: &GestuPalette,
) -> StyleRefinement {
    let mat = embossed_material(variant, palette);
    style = style
        .bg(mat.hover.bg)
        .border_color(mat.hover.border)
        .shadow(mat.hover.shadows);
    if let Some(fg) = mat.hover_fg {
        style = style.text_color(fg);
    }
    style
}

/// Refines a [`StyleRefinement`] with the embossed pressed state (`HorizonPlate` bevel inversion:
/// darkened face, vanished top specular, inverted top inner recess shadow, collapsed drop shadow).
pub fn style_embossed_active(
    style: StyleRefinement,
    variant: EmbossedVariant,
    palette: &GestuPalette,
) -> StyleRefinement {
    let mat = embossed_material(variant, palette);
    style
        .bg(mat.active.bg)
        .border_color(mat.active.border)
        .shadow(mat.active.shadows)
}

/// Applies the complete 4-layer embossed material (rest + single `.hover()` + single `.active()` +
/// `.focus_visible()`) to a clickable `Stateful<Div>`.
///
/// **GPUI Rule:** Do NOT chain another `.hover(...)` on the returned `Stateful<Div>` (GPUI
/// debug-asserts that `.hover(...)` is only registered once). If you need custom hover properties,
/// use [`apply_embossed_rest`] + [`style_embossed_hover`] + [`style_embossed_active`] instead.
pub fn style_embossed_surface(
    el: Stateful<Div>,
    variant: EmbossedVariant,
    palette: &GestuPalette,
    disabled: bool,
) -> Stateful<Div> {
    if disabled {
        return apply_embossed_rest(el, variant, palette, true).cursor_default();
    }
    let mat = embossed_material(variant, palette);
    let hover = mat.hover;
    let active = mat.active;
    let hover_fg = mat.hover_fg;
    let focus_border = argb_to_hsla(palette.primary);

    el.cursor_pointer()
        .border_1()
        .border_color(mat.rest.border)
        .bg(mat.rest.bg)
        .shadow(mat.rest.shadows)
        .text_color(mat.fg)
        .hover(move |mut s| {
            s = s
                .bg(hover.bg)
                .border_color(hover.border)
                .shadow(hover.shadows);
            if let Some(fg) = hover_fg {
                s = s.text_color(fg);
            }
            s
        })
        .active(move |s| {
            s.bg(active.bg)
                .border_color(active.border)
                .shadow(active.shadows)
        })
        .focus_visible(move |s| s.border_color(focus_border))
}

// ---------------------------------------------------------------------------
// Embossed Controls (Buttons, Icon Keys, Chips, Keycaps, Switches, Checkboxes)
// ---------------------------------------------------------------------------

/// Tactile embossed desktop button (`34px` tall, `r=10px`, `px(13px)`, `gap(7px)`) with full
/// vertical gradient, specular lip, bottom bevel, outer drop shadow, hover lift, and pressed bevel
/// inversion. Attach `.on_click(...)` directly (do NOT chain another `.hover(...)`).
pub fn embossed_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon_name: Option<IconName>,
    variant: EmbossedVariant,
    palette: &GestuPalette,
    disabled: bool,
) -> Stateful<Div> {
    let fg = embossed_foreground(variant, palette, disabled);
    let weight = match variant {
        EmbossedVariant::Primary | EmbossedVariant::Danger => FontWeight::SEMIBOLD,
        _ => FontWeight::MEDIUM,
    };
    let base = div()
        .id(id)
        .h(px(34.0))
        .rounded(px(GestuRadius::CONTROL))
        .px(px(13.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(7.0))
        .text_size(px(12.5))
        .font_weight(weight)
        .when_some(icon_name, |el, ic| el.child(icon(ic, px(14.5), fg)))
        .child(label.into());
    style_embossed_surface(base, variant, palette, disabled)
}

/// Square tactile embossed icon key (default desktop size `34×34px`, `r=10px`).
/// When `selected` is `true`, automatically upgrades to [`EmbossedVariant::Tonal`] with a frosted
/// `secondary` rim and `on_secondary_container` icon.
pub fn embossed_icon_button(
    id: impl Into<ElementId>,
    icon_name: IconName,
    size: f32,
    icon_size: f32,
    variant: EmbossedVariant,
    selected: bool,
    palette: &GestuPalette,
) -> Stateful<Div> {
    let effective = if selected {
        EmbossedVariant::Tonal
    } else {
        variant
    };
    let fg = embossed_foreground(effective, palette, false);
    let base = div()
        .id(id)
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .rounded(px(GestuRadius::CONTROL))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(icon_name, px(icon_size), fg));
    style_embossed_surface(base, effective, palette, false)
}

/// Interactive embossed chip (`h=30px`, `px=11px`, `r=12px`):
/// - `accent` → `Primary` embossed metal
/// - `selected` → `Tonal` frost embossed (`secondary_container` + `secondary@55%` rim)
/// - idle → quiet recessed neutral plate that lifts into embossed neutral on hover and inverts on press
pub fn embossed_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon_name: Option<IconName>,
    selected: bool,
    accent: bool,
    palette: &GestuPalette,
) -> Stateful<Div> {
    if accent || selected {
        let variant = if accent {
            EmbossedVariant::Primary
        } else {
            EmbossedVariant::Tonal
        };
        let fg = embossed_foreground(variant, palette, false);
        let base = div()
            .id(id)
            .h(px(30.0))
            .px(px(11.0))
            .rounded(px(GestuRadius::CHIP))
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .when_some(icon_name, |el, ic| el.child(icon(ic, px(13.5), fg)))
            .child(label.into());
        return style_embossed_surface(base, variant, palette, false);
    }

    // Idle chip: subtle recessed surface that lifts cleanly into an embossed plate on hover.
    let dark = palette.dark;
    let oled = palette.is_oled();
    let fg = argb_to_hsla(palette.on_background);
    let rest_bg = if oled {
        vertical_gradient(
            argb_to_hsla(palette.surface_container_low),
            argb_to_hsla(palette.surface_container_lowest),
        )
    } else if dark {
        vertical_gradient(
            argb_to_hsla(palette.surface_container),
            argb_to_hsla(palette.surface_container_low),
        )
    } else {
        vertical_gradient(
            argb_to_hsla(palette.surface_container_low),
            argb_to_hsla(palette.surface_container_high),
        )
    };
    let rest_border = if oled {
        argb_to_hsla(lighten_argb(palette.outline_variant, 0.16))
    } else {
        hairline(palette)
    };
    let rest_shadows = vec![
        BoxShadow::new(px(0.0), px(1.5), shadow_ink(if dark { 0.24 } else { 0.08 }))
            .blur_radius(px(2.0))
            .inset(),
        inset_bottom_bevel(specular_light(if dark { 0.05 } else { 0.55 }), 0.5),
    ];

    let hover_mat = embossed_material(EmbossedVariant::Neutral, palette);
    let hover_border = argb_to_hsla(lerp_argb(
        palette.outline_variant,
        palette.secondary,
        if oled { 0.52 } else { 0.42 },
    ));
    let focus_border = argb_to_hsla(palette.primary);

    div()
        .id(id)
        .cursor_pointer()
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(GestuRadius::CHIP))
        .border_1()
        .border_color(rest_border)
        .bg(rest_bg)
        .shadow(rest_shadows)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .hover(move |s| {
            s.bg(hover_mat.hover.bg)
                .border_color(hover_border)
                .shadow(hover_mat.hover.shadows)
        })
        .active(move |s| {
            s.bg(hover_mat.active.bg)
                .border_color(hover_mat.active.border)
                .shadow(hover_mat.active.shadows)
        })
        .focus_visible(move |s| s.border_color(focus_border))
        .when_some(icon_name, |el, ic| el.child(icon(ic, px(13.5), fg)))
        .child(label.into())
}

/// Recessed monochrome keyboard shortcut keycap (`Ctrl+,`, `Esc`, etc.).
pub fn keycap_badge(text: impl Into<SharedString>, palette: &GestuPalette) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(GestuRadius::SNUG))
        .bg(argb_to_hsla(palette.surface_container_lowest))
        .border_1()
        .border_color(if oled {
            argb_to_hsla(lighten_argb(palette.outline_variant, 0.20))
        } else {
            hairline(palette)
        })
        .shadow(vec![
            BoxShadow::new(px(0.0), px(1.5), shadow_ink(if dark { 0.36 } else { 0.12 }))
                .blur_radius(px(2.0))
                .inset(),
            BoxShadow::new(
                px(0.0),
                px(-1.25),
                specular_light(if oled { 0.11 } else if dark { 0.08 } else { 0.68 }),
            )
            .blur_radius(px(0.5))
            .inset(),
        ])
        .font_family("JetBrains Mono")
        .text_size(px(10.5))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(argb_to_hsla(palette.on_surface_variant))
        .child(text.into())
}

/// Shared internal implementation for tactile embossed pill switches.
#[allow(clippy::too_many_arguments)]
fn pill_switch_sized(
    id: impl Into<ElementId>,
    checked: bool,
    track_w: f32,
    track_h: f32,
    knob_size: f32,
    check_size: f32,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    let dark = palette.dark;
    let oled = palette.is_oled();

    let (track_bg, track_border, track_shadows, hover_bg, hover_border, hover_shadows, active_bg, active_shadows) =
        if checked {
            let on_top = lighten_argb(palette.primary, 0.12);
            let on_bot = darken_argb(palette.primary, 0.10);
            let h_top = lighten_argb(palette.primary, 0.18);
            let h_bot = darken_argb(palette.primary, 0.06);
            let a_top = darken_argb(palette.primary, 0.08);
            let a_bot = darken_argb(palette.primary, 0.16);
            (
                vertical_gradient(argb_to_hsla(on_top), argb_to_hsla(on_bot)),
                argb_alpha(palette.primary, if oled { 0.95 } else { 0.88 }),
                vec![
                    BoxShadow::new(
                        px(0.0),
                        px(2.0),
                        argb_alpha(palette.primary, if oled { 0.34 } else { 0.28 }),
                    )
                    .blur_radius(px(8.0)),
                    inset_top_specular(specular_light(0.26), 1.0),
                    inset_bottom_bevel(shadow_ink(0.20), 1.5),
                ],
                vertical_gradient(argb_to_hsla(h_top), argb_to_hsla(h_bot)),
                argb_to_hsla(lighten_argb(palette.primary, 0.16)),
                vec![
                    BoxShadow::new(
                        px(0.0),
                        px(2.0),
                        argb_alpha(palette.primary, if oled { 0.44 } else { 0.36 }),
                    )
                    .blur_radius(px(10.0)),
                    inset_top_specular(specular_light(0.34), 1.0),
                    inset_bottom_bevel(shadow_ink(0.18), 1.5),
                ],
                vertical_gradient(argb_to_hsla(a_top), argb_to_hsla(a_bot)),
                vec![
                    BoxShadow::new(px(0.0), px(1.0), argb_alpha(palette.primary, 0.18))
                        .blur_radius(px(4.0)),
                    inset_top_recess(0.28, 2.0),
                ],
            )
        } else {
            let off_top = palette.surface_container_lowest;
            let off_bot = if oled {
                palette.surface_container_low
            } else {
                palette.surface_container
            };
            let h_top = palette.surface_container_low;
            let h_bot = palette.surface_container_high;
            let a_top = darken_argb(palette.surface_container_lowest, 0.10);
            let a_bot = palette.surface_container_lowest;
            let rest_rim = if oled {
                argb_to_hsla(lighten_argb(palette.outline_variant, 0.22))
            } else {
                argb_to_hsla(palette.outline_variant)
            };
            let h_rim = argb_to_hsla(lerp_argb(
                palette.outline_variant,
                palette.primary,
                if oled { 0.48 } else { 0.36 },
            ));
            (
                vertical_gradient(argb_to_hsla(off_top), argb_to_hsla(off_bot)),
                rest_rim,
                vec![
                    BoxShadow::new(px(0.0), px(2.0), shadow_ink(if dark { 0.38 } else { 0.14 }))
                        .blur_radius(px(3.0))
                        .inset(),
                    BoxShadow::new(
                        px(0.0),
                        px(-1.5),
                        specular_light(if oled { 0.12 } else if dark { 0.09 } else { 0.70 }),
                    )
                    .blur_radius(px(0.75))
                    .inset(),
                ],
                vertical_gradient(argb_to_hsla(h_top), argb_to_hsla(h_bot)),
                h_rim,
                vec![
                    BoxShadow::new(px(0.0), px(1.75), shadow_ink(if dark { 0.34 } else { 0.12 }))
                        .blur_radius(px(2.5))
                        .inset(),
                    BoxShadow::new(
                        px(0.0),
                        px(-1.5),
                        specular_light(if dark { 0.13 } else { 0.78 }),
                    )
                    .blur_radius(px(0.75))
                    .inset(),
                ],
                vertical_gradient(argb_to_hsla(a_top), argb_to_hsla(a_bot)),
                vec![
                    BoxShadow::new(px(0.0), px(2.25), shadow_ink(if dark { 0.48 } else { 0.22 }))
                        .blur_radius(px(3.5))
                        .inset(),
                ],
            )
        };

    let knob_bg = if checked {
        vertical_gradient(
            argb_to_hsla(0xFFFF_FFFF),
            argb_to_hsla(lerp_argb(palette.primary, 0xFFFF_FFFF, 0.55)),
        )
    } else {
        vertical_gradient(
            argb_to_hsla(lighten_argb(palette.on_surface_variant, 0.18)),
            argb_to_hsla(palette.on_surface_variant),
        )
    };
    let knob_shadows = vec![
        BoxShadow::new(px(0.0), px(2.0), shadow_ink(if dark { 0.42 } else { 0.22 }))
            .blur_radius(px(4.0)),
        BoxShadow::new(px(0.0), px(1.0), specular_light(0.65))
            .blur_radius(px(0.5))
            .inset(),
    ];
    // High-contrast checkmark on the bright cream-metal knob across both light and dark themes.
    let check_color = if is_argb_dark(palette.primary) {
        argb_to_hsla(palette.primary)
    } else {
        argb_to_hsla(palette.on_primary)
    };
    let focus_border = argb_to_hsla(palette.primary);

    div()
        .id(id)
        .cursor_pointer()
        .w(px(track_w))
        .h(px(track_h))
        .flex_shrink_0()
        .rounded(px(GestuRadius::PILL))
        .bg(track_bg)
        .border_1()
        .border_color(track_border)
        .shadow(track_shadows)
        .px(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .when(checked, |d| d.justify_end())
        .when(!checked, |d| d.justify_start())
        .hover(move |s| {
            s.bg(hover_bg)
                .border_color(hover_border)
                .shadow(hover_shadows)
        })
        .active(move |s| s.bg(active_bg).shadow(active_shadows))
        .focus_visible(move |s| s.border_color(focus_border))
        .on_click(move |_, window, app| {
            on_toggle(window, app);
        })
        .child(
            div()
                .w(px(knob_size))
                .h(px(knob_size))
                .rounded(px(GestuRadius::PILL))
                .bg(knob_bg)
                .shadow(knob_shadows)
                .flex()
                .items_center()
                .justify_center()
                .when(checked, |k| {
                    k.child(icon(IconName::Check, px(check_size), check_color))
                }),
        )
}

/// Tactile 50×30 px embossed pill switch with a recessed OFF well, glowing gradient ON track,
/// and elevated metallic 24×24 px circular knob with check icon.
pub fn pill_switch(
    id: impl Into<ElementId>,
    checked: bool,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    pill_switch_sized(id, checked, 50.0, 30.0, 24.0, 12.5, palette, on_toggle)
}

/// Compact 40×22 px tactile embossed pill switch (16×16 px knob) for dense `gestu-ui` cards
/// and tight toolbars.
pub fn pill_switch_compact(
    id: impl Into<ElementId>,
    checked: bool,
    palette: &GestuPalette,
    on_toggle: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    pill_switch_sized(id, checked, 40.0, 22.0, 16.0, 9.5, palette, on_toggle)
}

/// Unified tactile embossed checkbox (default `20.0`, `r=6px`):
/// - **Unchecked**: recessed `surface_container_lowest` well with top inner shadow, `1.5px`
///   `outline_variant` border, and frost rim tint on hover.
/// - **Checked**: embossed `Tonal` frost gradient (`secondary_container`) + top specular inset +
///   `1.5px` `secondary@65%` rim + drop shadow + crisp SVG `IconName::Check`.
pub fn embossed_checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    size: f32,
    palette: &GestuPalette,
) -> Stateful<Div> {
    let dark = palette.dark;
    let oled = palette.is_oled();
    let check_size = (size * 0.65).clamp(10.0, 16.0);
    let focus_border = argb_to_hsla(palette.primary);

    if checked {
        let top = lighten_argb(palette.secondary_container, if dark { 0.14 } else { 0.22 });
        let bot = darken_argb(palette.secondary_container, if dark { 0.12 } else { 0.06 });
        let h_top = lighten_argb(palette.secondary_container, if dark { 0.20 } else { 0.30 });
        let h_bot = darken_argb(palette.secondary_container, if dark { 0.06 } else { 0.02 });
        let a_top = darken_argb(palette.secondary_container, 0.14);
        let a_bot = darken_argb(palette.secondary_container, 0.22);

        let spec_tint = lighten_argb(palette.secondary, 0.78);
        let rest_rim = argb_alpha(palette.secondary, if oled { 0.80 } else { 0.66 });
        let hover_rim = argb_alpha(palette.secondary, 0.90);
        let fg = argb_to_hsla(palette.on_secondary_container);

        div()
            .id(id)
            .cursor_pointer()
            .w(px(size))
            .h(px(size))
            .flex_shrink_0()
            .rounded(px(GestuRadius::SNUG))
            .border(px(GestuStroke::FOCUS))
            .border_color(rest_rim)
            .bg(vertical_gradient(argb_to_hsla(top), argb_to_hsla(bot)))
            .shadow(vec![
                BoxShadow::new(px(0.0), px(1.5), shadow_ink(if dark { 0.28 } else { 0.10 }))
                    .blur_radius(px(3.5)),
                inset_top_specular(
                    argb_alpha(spec_tint, if oled { 0.36 } else if dark { 0.28 } else { 0.70 }),
                    0.75,
                ),
            ])
            .hover(move |s| {
                s.bg(vertical_gradient(argb_to_hsla(h_top), argb_to_hsla(h_bot)))
                    .border_color(hover_rim)
                    .shadow(vec![
                        BoxShadow::new(
                            px(0.0),
                            px(2.0),
                            shadow_ink(if dark { 0.34 } else { 0.14 }),
                        )
                        .blur_radius(px(5.0)),
                        inset_top_specular(
                            argb_alpha(spec_tint, if dark { 0.38 } else { 0.82 }),
                            0.75,
                        ),
                    ])
            })
            .active(move |s| {
                s.bg(vertical_gradient(argb_to_hsla(a_top), argb_to_hsla(a_bot)))
                    .shadow(vec![inset_top_recess(if dark { 0.42 } else { 0.20 }, 2.0)])
            })
            .focus_visible(move |s| s.border_color(focus_border))
            .flex()
            .items_center()
            .justify_center()
            .child(icon(IconName::Check, px(check_size), fg))
    } else {
        let rest_rim = if oled {
            argb_to_hsla(lighten_argb(palette.outline_variant, 0.24))
        } else {
            argb_to_hsla(palette.outline_variant)
        };
        let hover_rim = argb_alpha(palette.secondary, if oled { 0.68 } else { 0.55 });
        let hover_bg = argb_to_hsla(palette.surface_container_low);
        let active_bg = argb_to_hsla(darken_argb(palette.surface_container_lowest, 0.08));

        div()
            .id(id)
            .cursor_pointer()
            .w(px(size))
            .h(px(size))
            .flex_shrink_0()
            .rounded(px(GestuRadius::SNUG))
            .border(px(GestuStroke::FOCUS))
            .border_color(rest_rim)
            .bg(argb_to_hsla(palette.surface_container_lowest))
            .shadow(vec![
                BoxShadow::new(px(0.0), px(2.0), shadow_ink(if dark { 0.36 } else { 0.14 }))
                    .blur_radius(px(2.5))
                    .inset(),
                BoxShadow::new(
                    px(0.0),
                    px(-1.25),
                    specular_light(if oled { 0.10 } else if dark { 0.07 } else { 0.65 }),
                )
                .blur_radius(px(0.5))
                .inset(),
            ])
            .hover(move |s| {
                s.bg(hover_bg).border_color(hover_rim).shadow(vec![
                    BoxShadow::new(px(0.0), px(1.5), shadow_ink(if dark { 0.30 } else { 0.11 }))
                        .blur_radius(px(2.0))
                        .inset(),
                ])
            })
            .active(move |s| {
                s.bg(active_bg)
                    .shadow(vec![inset_top_recess(if dark { 0.46 } else { 0.22 }, 2.5)])
            })
            .focus_visible(move |s| s.border_color(focus_border))
            .flex()
            .items_center()
            .justify_center()
    }
}

// ---------------------------------------------------------------------------
// Shared Architectural Surfaces, Heroes, Callouts, Approvals & Chrome
// ---------------------------------------------------------------------------

/// 2.5 px pill-rounded gold-to-frost horizontal gradient rule sitting beneath display titles &
/// wordmarks. Mirrors Android's `GestuAccentRule`.
pub fn accent_rule(palette: &GestuPalette, width_px: f32) -> Div {
    let w = width_px.max(12.0);
    div()
        .w(px(w))
        .h(px(2.5))
        .rounded(px(GestuRadius::PILL))
        .bg(horizontal_gradient(
            argb_to_hsla(palette.primary),
            argb_alpha(palette.secondary, 0.0),
        ))
}

/// 1 px top/bottom bar hairline: full-width `primary@14%` line with a centered `primary@55%`
/// highlight strip, mirroring Android's `GestuBarHairline`.
pub fn bar_hairline(palette: &GestuPalette) -> Div {
    div()
        .w_full()
        .h(px(1.0))
        .bg(argb_alpha(palette.primary, if palette.is_oled() { 0.20 } else { 0.14 }))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(140.0))
                .h_full()
                .bg(argb_alpha(palette.primary, 0.58)),
        )
}

/// Tactile embossed section/row icon medallion (`primary@16% -> primary@7%` vertical gradient,
/// `1px primary@26%` rim, subtle top specular inset). Mirrors Android's `SettingsRowIcon`.
pub fn section_icon_tile(
    icon_name: IconName,
    tile_size: f32,
    icon_size: f32,
    palette: &GestuPalette,
) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();
    let radius = (tile_size * 0.305).clamp(7.0, 12.0);
    div()
        .w(px(tile_size))
        .h(px(tile_size))
        .flex_shrink_0()
        .rounded(px(radius))
        .bg(vertical_gradient(
            argb_alpha(palette.primary, if oled { 0.21 } else { 0.16 }),
            argb_alpha(palette.primary, if oled { 0.09 } else { 0.07 }),
        ))
        .border_1()
        .border_color(argb_alpha(palette.primary, if oled { 0.36 } else { 0.26 }))
        .shadow(vec![inset_top_specular(
            specular_light(if oled { 0.18 } else if dark { 0.14 } else { 0.55 }),
            0.75,
        )])
        .flex()
        .items_center()
        .justify_center()
        .child(icon(icon_name, px(icon_size), argb_to_hsla(palette.primary)))
}

/// 36×36 px rounded-11 px icon tile (`section_icon_tile` at standard settings row dimensions).
pub fn row_icon_tile(palette: &GestuPalette, name: IconName) -> Div {
    section_icon_tile(name, 36.0, 17.0, palette)
}

/// Editorial Cinzel 28 px Bold page header + subtitle + 48×2.5 px gold accent gradient rule.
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
                .child(accent_rule(palette, 48.0)),
        )
}

/// Raised 16 px forged surface card (`surface_container -> surface_container_low` vertical sheen,
/// crisp OLED flat black with boosted rim on `#000000` canvases, layered outer elevation + top
/// specular lip).
pub fn card_plate(palette: &GestuPalette) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();

    if oled {
        return div()
            .rounded(px(GestuRadius::CARD))
            .bg(argb_to_hsla(palette.surface_container_lowest))
            .border_1()
            .border_color(argb_to_hsla(lighten_argb(palette.outline_variant, 0.24)))
            .shadow(vec![inset_top_specular(specular_light(0.11), 0.75)]);
    }

    div()
        .rounded(px(GestuRadius::CARD))
        .bg(vertical_gradient(
            argb_to_hsla(palette.surface_container),
            argb_to_hsla(palette.surface_container_low),
        ))
        .border_1()
        .border_color(argb_to_hsla(palette.outline_variant))
        .shadow(vec![
            BoxShadow::new(px(0.0), px(3.0), shadow_ink(if dark { 0.24 } else { 0.08 }))
                .blur_radius(px(10.0)),
            inset_top_specular(specular_light(if dark { 0.08 } else { 0.80 }), 0.75),
        ])
}

/// Atmospheric gold-lit hero card plate (`primary`-warmed 2-stop gradient, luminous `primary` rim,
/// ambient gold halo + grounded drop shadow + top luminous gold specular highlight).
pub fn hero_card_plate(palette: &GestuPalette) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();

    let (top, bot) = if oled {
        (
            lerp_argb(palette.surface_container_low, palette.primary, 0.08),
            palette.surface_container_lowest,
        )
    } else if dark {
        (
            lerp_argb(palette.surface_container_high, palette.primary, 0.14),
            palette.surface_container_low,
        )
    } else {
        (
            lerp_argb(palette.surface_bright, palette.primary, 0.10),
            palette.surface_container_low,
        )
    };

    div()
        .rounded(px(GestuRadius::CARD))
        .bg(vertical_gradient(argb_to_hsla(top), argb_to_hsla(bot)))
        .border_1()
        .border_color(argb_alpha(palette.primary, if oled { 0.55 } else { 0.42 }))
        .shadow(vec![
            BoxShadow::new(
                px(0.0),
                px(6.0),
                argb_alpha(palette.primary, if oled { 0.16 } else { 0.12 }),
            )
            .blur_radius(px(20.0)),
            BoxShadow::new(
                px(0.0),
                px(4.0),
                shadow_ink(if oled { 0.20 } else if dark { 0.32 } else { 0.10 }),
            )
            .blur_radius(px(12.0)),
            inset_top_specular(
                argb_alpha(
                    lighten_argb(palette.primary, 0.50),
                    if oled { 0.40 } else { 0.34 },
                ),
                1.0,
            ),
        ])
}

/// Pro-glow card plate used for Pro highlights, Adaptive Whiteboard hero, and plan comparisons.
/// Delegates directly to [`hero_card_plate`].
pub fn pro_glow_card_plate(palette: &GestuPalette) -> Div {
    hero_card_plate(palette)
}

/// Sunken `surface_container_lowest` recessed well (`r=10px`, `1px` hairline border, inset top
/// shadow + subtle bottom catch-light) for text inputs, command blocks, and detail wells.
pub fn recessed_well(palette: &GestuPalette) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();
    div()
        .rounded(px(GestuRadius::CONTROL))
        .bg(argb_to_hsla(palette.surface_container_lowest))
        .border_1()
        .border_color(if oled {
            argb_to_hsla(lighten_argb(palette.outline_variant, 0.20))
        } else {
            hairline(palette)
        })
        .shadow(vec![
            BoxShadow::new(px(0.0), px(2.0), shadow_ink(if dark { 0.34 } else { 0.10 }))
                .blur_radius(px(3.0))
                .inset(),
            BoxShadow::new(
                px(0.0),
                px(-1.5),
                specular_light(if oled { 0.09 } else if dark { 0.06 } else { 0.65 }),
            )
            .blur_radius(px(0.75))
            .inset(),
        ])
}

/// Semantic tone for callouts, alerts, and approval cards (100% derived from `GestuSemantics` +
/// active realm `GestuPalette`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalloutTone {
    Info,
    Success,
    Warning,
    Error,
    Accent,
}

impl CalloutTone {
    /// Returns `(accent_argb, container_argb, on_container_argb, default_icon)`.
    fn resolve(self, palette: &GestuPalette) -> (u32, u32, u32, IconName) {
        let sem = GestuSemantics::for_palette(palette);
        match self {
            Self::Info => (
                sem.status_info,
                sem.status_info_container,
                sem.on_status_info_container,
                IconName::Info,
            ),
            Self::Success => (
                sem.status_ok,
                sem.status_ok_container,
                sem.on_status_ok_container,
                IconName::CircleCheck,
            ),
            Self::Warning => (
                sem.status_warn,
                sem.status_warn_container,
                sem.on_status_warn_container,
                IconName::TriangleAlert,
            ),
            Self::Error => (
                palette.error,
                palette.error_container,
                palette.on_error_container,
                IconName::CircleAlert,
            ),
            Self::Accent => (
                palette.primary,
                palette.primary_container,
                palette.on_primary_container,
                IconName::Sparkles,
            ),
        }
    }
}

/// Custom multi-child callout shell with a tinted 2-stop semantic gradient, `1px` semantic border,
/// crisp `3px` left accent border, and top specular inset.
pub fn callout_shell(tone: CalloutTone, palette: &GestuPalette) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();
    let (accent, container, _, _) = tone.resolve(palette);

    let (top, bot) = if oled {
        (
            lerp_argb(palette.surface_container_low, container, 0.34),
            palette.surface_container_lowest,
        )
    } else if dark {
        (
            lerp_argb(palette.surface_container, container, 0.42),
            lerp_argb(palette.surface_container_low, container, 0.24),
        )
    } else {
        (
            lerp_argb(palette.surface_bright, container, 0.62),
            lerp_argb(palette.surface_container_low, container, 0.42),
        )
    };

    div()
        .rounded(px(GestuRadius::CHIP))
        .overflow_hidden()
        .bg(vertical_gradient(argb_to_hsla(top), argb_to_hsla(bot)))
        .border_1()
        .border_l(px(3.0))
        .border_color(argb_alpha(accent, if oled { 0.54 } else { 0.42 }))
        .shadow(vec![
            BoxShadow::new(
                px(0.0),
                px(2.0),
                shadow_ink(if oled { 0.14 } else if dark { 0.20 } else { 0.06 }),
            )
            .blur_radius(px(6.0)),
            inset_top_specular(
                argb_alpha(
                    lighten_argb(accent, 0.65),
                    if oled { 0.18 } else if dark { 0.14 } else { 0.55 },
                ),
                0.75,
            ),
        ])
}

/// Complete semantic callout / alert box driven by [`GestuSemantics`]: tinted 2-stop vertical
/// gradient, crisp `3px` luminous left accent strip, `1px` semantic border (`@38%`), top specular
/// inset, squircle Lucide SVG icon medallion (zero Unicode glyphs!), optional title, and body.
pub fn callout_box(
    tone: CalloutTone,
    icon_override: Option<IconName>,
    title: Option<&str>,
    body: impl IntoElement,
    palette: &GestuPalette,
) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();
    let (accent, container, on_container, default_icon) = tone.resolve(palette);
    let glyph = icon_override.unwrap_or(default_icon);
    let title_owned = title.map(str::to_string);

    let (top, bot) = if oled {
        (
            lerp_argb(palette.surface_container_low, container, 0.34),
            palette.surface_container_lowest,
        )
    } else if dark {
        (
            lerp_argb(palette.surface_container, container, 0.42),
            lerp_argb(palette.surface_container_low, container, 0.24),
        )
    } else {
        (
            lerp_argb(palette.surface_bright, container, 0.62),
            lerp_argb(palette.surface_container_low, container, 0.42),
        )
    };

    div()
        .w_full()
        .min_w_0()
        .rounded(px(GestuRadius::CHIP))
        .overflow_hidden()
        .bg(vertical_gradient(argb_to_hsla(top), argb_to_hsla(bot)))
        .border_1()
        .border_color(argb_alpha(accent, if oled { 0.50 } else { 0.38 }))
        .shadow(vec![
            BoxShadow::new(
                px(0.0),
                px(2.0),
                shadow_ink(if oled { 0.14 } else if dark { 0.20 } else { 0.06 }),
            )
            .blur_radius(px(6.0)),
            inset_top_specular(
                argb_alpha(
                    lighten_argb(accent, 0.65),
                    if oled { 0.18 } else if dark { 0.14 } else { 0.55 },
                ),
                0.75,
            ),
        ])
        .flex()
        .flex_row()
        .items_stretch()
        .child(
            div()
                .w(px(3.0))
                .flex_shrink_0()
                .bg(vertical_gradient(
                    argb_to_hsla(lighten_argb(accent, 0.12)),
                    argb_alpha(accent, 0.65),
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(26.0))
                        .h(px(26.0))
                        .flex_shrink_0()
                        .rounded(px(GestuRadius::SMALL))
                        .bg(vertical_gradient(
                            argb_alpha(accent, if dark { 0.22 } else { 0.18 }),
                            argb_alpha(accent, if dark { 0.10 } else { 0.08 }),
                        ))
                        .border_1()
                        .border_color(argb_alpha(accent, 0.42))
                        .shadow(vec![inset_top_specular(
                            specular_light(if dark { 0.14 } else { 0.55 }),
                            0.5,
                        )])
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(glyph, px(14.0), argb_to_hsla(accent))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .when_some(title_owned, |el, t| {
                            el.child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(on_container))
                                    .child(t),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(18.0))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(body),
                        ),
                ),
        )
}

/// Canonical elevated `r=16px` approval card surface shared by `approvals.rs` and `chat.rs`:
/// accent-tinted 2-stop gradient, `1px accent@48%` border, ambient halo + grounded drop shadow +
/// top specular highlight.
pub fn approval_card_shell(tone: CalloutTone, palette: &GestuPalette) -> Div {
    let dark = palette.dark;
    let oled = palette.is_oled();
    let (accent, _, _, _) = tone.resolve(palette);

    let (top, bot) = if oled {
        (
            lerp_argb(palette.surface_container_low, accent, 0.10),
            palette.surface_container_lowest,
        )
    } else if dark {
        (
            lerp_argb(palette.surface_container, accent, 0.11),
            palette.surface_container_low,
        )
    } else {
        (
            lerp_argb(palette.surface_bright, accent, 0.09),
            palette.surface_container_low,
        )
    };

    div()
        .rounded(px(GestuRadius::CARD))
        .bg(vertical_gradient(argb_to_hsla(top), argb_to_hsla(bot)))
        .border_1()
        .border_color(argb_alpha(accent, if oled { 0.60 } else { 0.48 }))
        .shadow(vec![
            BoxShadow::new(
                px(0.0),
                px(4.0),
                argb_alpha(accent, if oled { 0.16 } else if dark { 0.12 } else { 0.08 }),
            )
            .blur_radius(px(16.0)),
            BoxShadow::new(
                px(0.0),
                px(4.0),
                shadow_ink(if oled { 0.18 } else if dark { 0.30 } else { 0.10 }),
            )
            .blur_radius(px(12.0)),
            inset_top_specular(
                argb_alpha(
                    lighten_argb(accent, 0.65),
                    if oled { 0.34 } else if dark { 0.26 } else { 0.55 },
                ),
                1.0,
            ),
        ])
}

/// Theme-aware full-viewport modal backdrop driven by [`GestuSemantics::overlay_scrim`].
pub fn modal_backdrop(palette: &GestuPalette) -> Div {
    let sem = GestuSemantics::for_palette(palette);
    div()
        .absolute()
        .inset_0()
        .bg(argb_to_hsla(sem.overlay_scrim))
}

/// Reusable Pro-gated locked feature card (`hero_card_plate`, tactile lock icon medallion,
/// gold `PRO` badge, clear explanation, reassuring free-tier note, and embossed primary CTA).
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
    hero_card_plate(palette)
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
                .child(section_icon_tile(IconName::Lock, 38.0, 18.0, palette))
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
                                .bg(vertical_gradient(
                                    argb_to_hsla(lighten_argb(palette.primary_container, 0.08)),
                                    argb_to_hsla(palette.primary_container),
                                ))
                                .border_1()
                                .border_color(argb_alpha(palette.primary, 0.42))
                                .shadow(vec![inset_top_specular(
                                    specular_light(if palette.dark { 0.16 } else { 0.55 }),
                                    0.5,
                                )])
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
                embossed_button(id, cta_label, None, EmbossedVariant::Primary, palette, false)
                    .rounded(px(GestuRadius::PILL))
                    .px(px(GestuSpacing::LG))
                    .on_click(move |_, window, app| {
                        on_cta(window, app);
                    }),
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK_PALETTE, LIGHT_PALETTE, palette_for};
    use gestu_storage::models::{CanvasBackground, ThemeMode};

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

    #[test]
    fn embossed_materials_have_valid_gradients_shadows_and_contrast_across_palettes() {
        let oled_palette = DARK_PALETTE.with_black_background();
        let palettes = [
            ("dark", DARK_PALETTE),
            ("light", LIGHT_PALETTE),
            ("oled", oled_palette),
        ];
        let solid_variants = [
            EmbossedVariant::Primary,
            EmbossedVariant::Tonal,
            EmbossedVariant::Neutral,
            EmbossedVariant::Danger,
        ];

        for (label, pal) in palettes {
            for variant in solid_variants {
                let mat = embossed_material(variant, &pal);
                assert_ne!(
                    mat.rest.top_argb, mat.rest.bottom_argb,
                    "{label}/{variant:?} rest gradient must be non-flat"
                );
                assert!(
                    rel_lum(mat.rest.top_argb) > rel_lum(mat.rest.bottom_argb),
                    "{label}/{variant:?} rest top must be lighter than bottom"
                );
                assert!(
                    rel_lum(mat.hover.top_argb) > rel_lum(mat.rest.top_argb),
                    "{label}/{variant:?} hover top must lift brighter than rest"
                );
                assert!(
                    rel_lum(mat.active.top_argb) < rel_lum(mat.rest.top_argb),
                    "{label}/{variant:?} active top must darken on press"
                );
                assert!(
                    mat.rest.shadows.len() >= 3,
                    "{label}/{variant:?} rest needs outer + top specular + bottom bevel shadows"
                );
                assert!(
                    mat.active.shadows.iter().any(|s| s.inset && s.offset.y > px(0.0)),
                    "{label}/{variant:?} active state must invert top bevel into inset recess"
                );

                // Foreground contrast against midpoint of rest gradient meets WCAG AA.
                let mid_bg = lerp_argb(mat.rest.top_argb, mat.rest.bottom_argb, 0.5);
                let fg_argb = match variant {
                    EmbossedVariant::Primary => pal.on_primary,
                    EmbossedVariant::Tonal => pal.on_secondary_container,
                    EmbossedVariant::Neutral => pal.on_background,
                    EmbossedVariant::Danger => pal.on_error,
                    EmbossedVariant::Ghost => pal.on_surface_variant,
                };
                let c = ratio(fg_argb, mid_bg);
                assert!(
                    c >= 4.5,
                    "{label}/{variant:?} contrast {c:.2} below 4.5 against embossed face"
                );
            }

            // Ghost variant: transparent at rest, shadowed on hover & recessed on active.
            let ghost = embossed_material(EmbossedVariant::Ghost, &pal);
            assert!(ghost.rest.shadows.is_empty());
            assert!(!ghost.hover.shadows.is_empty());
            assert!(
                ghost.active.shadows.iter().any(|s| s.inset && s.offset.y > px(0.0)),
                "{label}/Ghost active must recess"
            );
        }

        // Verify all 17 themes produce non-flat primary & neutral gradients.
        for mode in ThemeMode::ALL {
            let pal = palette_for(
                *mode,
                CanvasBackground::default(),
                "",
                "#64B2FF",
                "#7CE8B4",
                "#10131A",
                true,
            );
            for variant in solid_variants {
                let mat = embossed_material(variant, &pal);
                assert_ne!(
                    mat.rest.top_argb, mat.rest.bottom_argb,
                    "{mode:?}/{variant:?} gradient must not collapse"
                );
            }
        }
    }

    #[test]
    fn tactile_primitives_construct_cleanly_across_dark_light_oled() {
        let palettes = [
            DARK_PALETTE,
            LIGHT_PALETTE,
            DARK_PALETTE.with_black_background(),
        ];
        for pal in &palettes {
            for variant in [
                EmbossedVariant::Primary,
                EmbossedVariant::Tonal,
                EmbossedVariant::Neutral,
                EmbossedVariant::Danger,
                EmbossedVariant::Ghost,
            ] {
                let _ = embossed_button("btn", "Save", Some(IconName::Check), variant, pal, false);
                let _ = embossed_button("btn-dis", "Save", None, variant, pal, true);
                let _ = embossed_icon_button("ic", IconName::Settings, 34.0, 16.0, variant, false, pal);
                let _ = embossed_icon_button("ic-sel", IconName::Settings, 34.0, 16.0, variant, true, pal);
            }
            let _ = embossed_chip("c1", "Idle", None, false, false, pal);
            let _ = embossed_chip("c2", "Selected", Some(IconName::Check), true, false, pal);
            let _ = embossed_chip("c3", "Accent", None, false, true, pal);
            let _ = keycap_badge("Ctrl+,", pal);
            let _ = pill_switch("sw-on", true, pal, |_, _| {});
            let _ = pill_switch("sw-off", false, pal, |_, _| {});
            let _ = pill_switch_compact("sw-c-on", true, pal, |_, _| {});
            let _ = pill_switch_compact("sw-c-off", false, pal, |_, _| {});
            let _ = embossed_checkbox("cb-on", true, 20.0, pal);
            let _ = embossed_checkbox("cb-off", false, 20.0, pal);
            let _ = card_plate(pal);
            let _ = hero_card_plate(pal);
            let _ = pro_glow_card_plate(pal);
            let _ = section_icon_tile(IconName::Sparkles, 36.0, 17.0, pal);
            let _ = recessed_well(pal);
            let _ = modal_backdrop(pal);
            let _ = page_header("Title", "Subtitle", pal);
            let _ = accent_rule(pal, 48.0);
            let _ = bar_hairline(pal);
            let _ = locked_feature_panel("lock-cta", "Pro", "Body", Some("Free note"), "Upgrade", pal, |_, _| {});

            for tone in [
                CalloutTone::Info,
                CalloutTone::Success,
                CalloutTone::Warning,
                CalloutTone::Error,
                CalloutTone::Accent,
            ] {
                let _ = callout_shell(tone, pal);
                let _ = callout_box(tone, None, Some("Notice"), "Details", pal);
                let _ = approval_card_shell(tone, pal);
            }
        }
    }
}
