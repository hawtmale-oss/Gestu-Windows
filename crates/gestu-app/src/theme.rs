use std::borrow::Cow;

use gestu_storage::models::{CanvasBackground, ThemeMode};
use gpui_kit::{App, Hsla, Rgba, px};

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct GestuPalette {
    pub dark: bool,
    pub primary: u32,
    pub on_primary: u32,
    pub primary_container: u32,
    pub on_primary_container: u32,
    pub secondary: u32,
    pub on_secondary: u32,
    pub secondary_container: u32,
    pub on_secondary_container: u32,
    pub tertiary: u32,
    pub on_tertiary: u32,
    pub tertiary_container: u32,
    pub on_tertiary_container: u32,
    pub background: u32,
    pub on_background: u32,
    pub surface_variant: u32,
    pub surface_bright: u32,
    pub surface_container_lowest: u32,
    pub surface_container_low: u32,
    pub surface_container: u32,
    pub surface_container_high: u32,
    pub surface_container_highest: u32,
    pub on_surface_variant: u32,
    pub outline: u32,
    pub outline_variant: u32,
    pub error: u32,
    pub on_error: u32,
    pub error_container: u32,
    pub on_error_container: u32,
}

impl GestuPalette {
    pub fn is_oled(&self) -> bool {
        self.background == 0xFF00_0000
    }

    pub fn with_black_background(mut self) -> Self {
        self.background = 0xFF00_0000;
        self.surface_container_lowest = 0xFF00_0000;
        self
    }

    pub fn with_canvas(mut self, canvas: CanvasBackground, custom_hex: &str) -> Self {
        match canvas {
            CanvasBackground::ThemeDefault => {}
            CanvasBackground::OledBlack => {
                self.dark = true;
                self.background = 0xFF00_0000;
                self.on_background = 0xFFF2_F6FC;
                self.surface_container_lowest = 0xFF00_0000;
                self.surface_container_low = 0xFF0B_0E14;
                self.surface_container = 0xFF11_1622;
                self.surface_container_high = 0xFF17_1E2D;
                self.surface_container_highest = 0xFF23_2C3D;
                self.surface_variant = 0xFF2A_3346;
                self.surface_bright = 0xFF2E_3647;
            }
            CanvasBackground::DeepObsidian => {
                self.dark = true;
                self.background = 0xFF0B_0A08;
                self.on_background = 0xFFF2_F0EB;
                self.surface_container_lowest = 0xFF06_0504;
                self.surface_container_low = 0xFF14_120F;
                self.surface_container = 0xFF1A_1814;
                self.surface_container_high = 0xFF24_211B;
                self.surface_container_highest = 0xFF2F_2B23;
                self.surface_variant = 0xFF3A_352C;
                self.surface_bright = 0xFF3E_382E;
            }
            CanvasBackground::MidnightSlate => {
                self.dark = true;
                self.background = 0xFF0B_1017;
                self.on_background = 0xFFEA_F1F8;
                self.surface_container_lowest = 0xFF06_0A10;
                self.surface_container_low = 0xFF11_1822;
                self.surface_container = 0xFF17_202D;
                self.surface_container_high = 0xFF20_2C3D;
                self.surface_container_highest = 0xFF2A_394E;
                self.surface_variant = 0xFF34_4456;
                self.surface_bright = 0xFF33_4659;
            }
            CanvasBackground::ForestMist => {
                self.dark = true;
                self.background = 0xFF0A_1410;
                self.on_background = 0xFFE8_F2EC;
                self.surface_container_lowest = 0xFF06_0C0A;
                self.surface_container_low = 0xFF10_1E18;
                self.surface_container = 0xFF16_2820;
                self.surface_container_high = 0xFF1F_362B;
                self.surface_container_highest = 0xFF29_4437;
                self.surface_variant = 0xFF31_4B3E;
                self.surface_bright = 0xFF2F_4A3D;
            }
            CanvasBackground::WarmParchment => {
                self.dark = false;
                self.background = 0xFFF2_ECE1;
                self.on_background = 0xFF1A_1713;
                self.surface_container_lowest = 0xFFE6_DFD2;
                self.surface_container_low = 0xFFE9_E2D5;
                self.surface_container = 0xFFF7_F3EC;
                self.surface_container_high = 0xFFDF_D7C8;
                self.surface_container_highest = 0xFFD5_CCBC;
                self.surface_variant = 0xFFDC_D3C4;
                self.surface_bright = 0xFFFA_F7F2;
            }
            CanvasBackground::CustomColor => {
                if let Some(bg) = parse_hex_argb(custom_hex) {
                    let is_dark = is_argb_dark(bg);
                    self.dark = is_dark;
                    self.background = bg;
                    self.on_background = if is_dark { 0xFFF2_F5FA } else { 0xFF14_1821 };
                    self.surface_container_lowest = if is_dark {
                        if bg == 0xFF00_0000 {
                            0xFF00_0000
                        } else {
                            lerp_argb(bg, 0xFF00_0000, 0.35)
                        }
                    } else {
                        lerp_argb(bg, 0xFF16_1A22, 0.04)
                    };
                    self.surface_container_low = lerp_argb(bg, self.on_background, 0.04);
                    self.surface_container = lerp_argb(bg, self.on_background, 0.08);
                    self.surface_container_high = lerp_argb(bg, self.on_background, 0.13);
                    self.surface_container_highest = lerp_argb(bg, self.on_background, 0.18);
                    self.surface_variant =
                        lerp_argb(bg, self.on_background, if is_dark { 0.18 } else { 0.09 });
                    self.surface_bright = if is_dark {
                        lerp_argb(bg, self.on_background, 0.22)
                    } else {
                        lerp_argb(bg, 0xFFF0_F2F5, 0.50)
                    };
                }
            }
        }
        self
    }

    pub fn dwm_rgb(&self) -> (bool, u32, u32, u32) {
        (
            self.dark,
            self.surface_container & 0x00FF_FFFF,
            self.on_background & 0x00FF_FFFF,
            self.outline_variant & 0x00FF_FFFF,
        )
    }
}

pub fn argb_to_hsla(argb: u32) -> Hsla {
    let a = ((argb >> 24) & 0xFF) as f32 / 255.0;
    let r = ((argb >> 16) & 0xFF) as f32 / 255.0;
    let g = ((argb >> 8) & 0xFF) as f32 / 255.0;
    let b = (argb & 0xFF) as f32 / 255.0;
    Rgba { r, g, b, a }.into()
}

pub fn argb_alpha(argb: u32, alpha: f32) -> Hsla {
    let mut c = argb_to_hsla(argb);
    c.a = alpha.clamp(0.0, 1.0);
    c
}

pub fn parse_hex_argb(hex: &str) -> Option<u32> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() == 6 {
        u32::from_str_radix(clean, 16)
            .ok()
            .map(|rgb| 0xFF00_0000 | rgb)
    } else if clean.len() == 8 {
        u32::from_str_radix(clean, 16).ok()
    } else {
        None
    }
}

pub fn lerp_argb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |ca: u32, cb: u32| -> u32 {
        ((ca as f32) + ((cb as f32) - (ca as f32)) * t)
            .round()
            .clamp(0.0, 255.0) as u32
    };
    let r = mix((a >> 16) & 0xFF, (b >> 16) & 0xFF);
    let g = mix((a >> 8) & 0xFF, (b >> 8) & 0xFF);
    let bl = mix(a & 0xFF, b & 0xFF);
    0xFF00_0000 | (r << 16) | (g << 8) | bl
}

/// Blends an opaque ARGB color toward pure white by `t` (`0.0..=1.0`).
pub fn lighten_argb(argb: u32, t: f32) -> u32 {
    lerp_argb(argb, 0xFFFF_FFFF, t)
}

/// Blends an opaque ARGB color toward pure black by `t` (`0.0..=1.0`).
pub fn darken_argb(argb: u32, t: f32) -> u32 {
    lerp_argb(argb, 0xFF00_0000, t)
}

fn relative_luminance(argb: u32) -> f64 {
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

fn contrast_ratio(l1: f64, l2: f64) -> f64 {
    let hi = l1.max(l2);
    let lo = l1.min(l2);
    (hi + 0.05) / (lo + 0.05)
}

pub fn is_argb_dark(argb: u32) -> bool {
    relative_luminance(argb) < 0.35
}

fn ensure_aa_accent(accent: u32, bg: u32, dark_bg: bool) -> u32 {
    let bg_lum = relative_luminance(bg);
    if contrast_ratio(relative_luminance(accent), bg_lum) >= 4.5 {
        return accent;
    }
    let target = if dark_bg { 0xFFFF_FFFF } else { 0xFF0E_1117 };
    for step in 1..=20 {
        let cand = lerp_argb(accent, target, step as f32 / 20.0);
        if contrast_ratio(relative_luminance(cand), bg_lum) >= 4.5 {
            return cand;
        }
    }
    if dark_bg { 0xFFE6_ECF5 } else { 0xFF1A_2438 }
}

fn pick_contrasting_on_accent(accent: u32) -> u32 {
    let accent_lum = relative_luminance(accent);
    let soft_light = 0xFFF6_F8FC;
    let soft_dark = 0xFF0E_1117;
    let soft_l = contrast_ratio(relative_luminance(soft_light), accent_lum);
    let soft_d = contrast_ratio(relative_luminance(soft_dark), accent_lum);
    let best_soft = if soft_l >= soft_d {
        (soft_light, soft_l)
    } else {
        (soft_dark, soft_d)
    };
    if best_soft.1 >= 4.5 {
        return best_soft.0;
    }
    let white_r = contrast_ratio(1.0, accent_lum);
    let black_r = contrast_ratio(0.0, accent_lum);
    if white_r >= black_r {
        0xFFFF_FFFF
    } else {
        0xFF00_0000
    }
}

pub fn custom_palette_from_hex(
    primary_hex: &str,
    secondary_hex: &str,
    bg_hex: &str,
) -> GestuPalette {
    let bg = parse_hex_argb(bg_hex).unwrap_or(0xFF10_131A);
    let dark = is_argb_dark(bg);
    let on_bg = if dark { 0xFFF2_F6FC } else { 0xFF14_1821 };
    let primary = ensure_aa_accent(parse_hex_argb(primary_hex).unwrap_or(0xFF64_B2FF), bg, dark);
    let secondary = ensure_aa_accent(
        parse_hex_argb(secondary_hex).unwrap_or(0xFF7C_E8B4),
        bg,
        dark,
    );
    let tertiary = ensure_aa_accent(lerp_argb(primary, secondary, 0.5), bg, dark);
    let primary_container = lerp_argb(bg, primary, if dark { 0.26 } else { 0.20 });
    let secondary_container = lerp_argb(bg, secondary, if dark { 0.24 } else { 0.18 });
    let tertiary_container = lerp_argb(bg, tertiary, if dark { 0.24 } else { 0.18 });
    let surface_container_lowest = if dark {
        if bg == 0xFF00_0000 {
            0xFF00_0000
        } else {
            lerp_argb(bg, 0xFF00_0000, 0.35)
        }
    } else {
        lerp_argb(bg, 0xFF16_1A22, 0.04)
    };
    let surface_variant = lerp_argb(bg, on_bg, if dark { 0.18 } else { 0.09 });
    let surface_bright = if dark {
        lerp_argb(bg, on_bg, 0.23)
    } else {
        lerp_argb(bg, 0xFFF0_F2F5, 0.50)
    };
    GestuPalette {
        dark,
        primary,
        on_primary: pick_contrasting_on_accent(primary),
        primary_container,
        on_primary_container: pick_contrasting_on_accent(primary_container),
        secondary,
        on_secondary: pick_contrasting_on_accent(secondary),
        secondary_container,
        on_secondary_container: pick_contrasting_on_accent(secondary_container),
        tertiary,
        on_tertiary: pick_contrasting_on_accent(tertiary),
        tertiary_container,
        on_tertiary_container: pick_contrasting_on_accent(tertiary_container),
        background: bg,
        on_background: on_bg,
        surface_variant,
        surface_bright,
        surface_container_lowest,
        surface_container_low: lerp_argb(bg, on_bg, 0.04),
        surface_container: lerp_argb(bg, on_bg, 0.08),
        surface_container_high: lerp_argb(bg, on_bg, 0.12),
        surface_container_highest: lerp_argb(bg, on_bg, 0.17),
        on_surface_variant: lerp_argb(on_bg, bg, 0.25),
        outline: lerp_argb(bg, on_bg, 0.45),
        outline_variant: lerp_argb(bg, on_bg, 0.16),
        error: if dark { 0xFFFF_B4AB } else { 0xFF9E_1B1B },
        on_error: if dark { 0xFF69_0005 } else { 0xFFFF_F0EF },
        error_container: if dark { 0xFF93_000A } else { 0xFFF6_C8C4 },
        on_error_container: if dark { 0xFFFF_DAD6 } else { 0xFF3D_0606 },
    }
}

pub fn palette_for(
    mode: ThemeMode,
    canvas: CanvasBackground,
    custom_canvas_hex: &str,
    custom_primary_hex: &str,
    custom_secondary_hex: &str,
    custom_bg_hex: &str,
    system_is_dark: bool,
) -> GestuPalette {
    let base = match mode {
        ThemeMode::System => {
            if system_is_dark {
                DARK_PALETTE
            } else {
                LIGHT_PALETTE
            }
        }
        ThemeMode::Light => LIGHT_PALETTE,
        ThemeMode::Dark => DARK_PALETTE,
        ThemeMode::OledBlack => DARK_PALETTE.with_black_background(),
        ThemeMode::FrostIron => FROST_IRON,
        ThemeMode::EmberAsh => EMBER_ASH,
        ThemeMode::SeidrViolet => SEIDR_VIOLET,
        ThemeMode::TideSalt => TIDE_SALT,
        ThemeMode::BloodBronze => BLOOD_BRONZE,
        ThemeMode::BirchSage => BIRCH_SAGE,
        ThemeMode::LinenCobalt => LINEN_COBALT,
        ThemeMode::LanternSlate => LANTERN_SLATE,
        ThemeMode::LinuxTerminal => LINUX_TERMINAL,
        ThemeMode::LinuxUbuntu => LINUX_UBUNTU,
        ThemeMode::AppleLight => APPLE_LIGHT,
        ThemeMode::AppleDark => APPLE_DARK,
        ThemeMode::Custom => {
            custom_palette_from_hex(custom_primary_hex, custom_secondary_hex, custom_bg_hex)
        }
    };
    base.with_canvas(canvas, custom_canvas_hex)
}

/// Quiet hairline border derived from on_background at low opacity.
pub fn hairline(palette: &GestuPalette) -> Hsla {
    argb_alpha(
        palette.on_background,
        if palette.dark { 0.09 } else { 0.12 },
    )
}

/// Synchronizes `gpui_component::Theme` (dark/light mode, fonts, radii, inputs, buttons,
/// scrollbars, borders) to the active `GestuPalette` so kit widgets never fall back to default
/// stark white light-mode chrome on dark themes.
pub fn sync_gpui_theme(palette: &GestuPalette, cx: &mut App) {
    let target_mode = if palette.dark {
        gpui_kit::component::ThemeMode::Dark
    } else {
        gpui_kit::component::ThemeMode::Light
    };
    if gpui_kit::component::Theme::global(cx).mode != target_mode {
        gpui_kit::component::Theme::change(target_mode, None, cx);
    }

    let hairline_col = hairline(palette);
    gpui_kit::component::Theme::update(cx, |theme| {
        theme.font_family = "Plus Jakarta Sans".into();
        theme.mono_font_family = "JetBrains Mono".into();
        theme.font_size = px(14.0);
        theme.mono_font_size = px(12.5);
        theme.radius = px(10.0);
        theme.radius_lg = px(16.0);
        // Keep gpui-component shadows and 3px outer focus rings off: Gestu renders custom
        // embossed shadows and crisp focus borders on its own outer containers, and borderless
        // `Input`/`Textarea` widgets use `.appearance(false).bordered(false)` inside recessed wells.
        theme.shadow = false;
        theme.focus_ring = false;

        let c = &mut theme.colors;
        c.background = argb_to_hsla(palette.background);
        c.foreground = argb_to_hsla(palette.on_background);
        c.muted = argb_to_hsla(palette.surface_container);
        c.muted_foreground = argb_to_hsla(palette.on_surface_variant);
        c.border = hairline_col;
        c.input = argb_to_hsla(palette.surface_container_high);
        c.ring = argb_alpha(palette.primary, 0.55);
        c.caret = argb_to_hsla(palette.primary);
        c.selection = argb_alpha(palette.primary, 0.28);

        c.primary = argb_to_hsla(palette.primary);
        c.primary_foreground = argb_to_hsla(palette.on_primary);
        c.primary_hover = argb_alpha(palette.primary, 0.88);
        c.primary_active = argb_alpha(palette.primary, 0.78);
        c.button_primary = c.primary;
        c.button_primary_foreground = c.primary_foreground;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;

        c.secondary = argb_to_hsla(palette.surface_container_high);
        c.secondary_foreground = argb_to_hsla(palette.on_background);
        c.secondary_hover = argb_to_hsla(palette.surface_container_highest);
        c.secondary_active = argb_to_hsla(palette.primary_container);
        c.button = c.secondary;
        c.button_foreground = c.secondary_foreground;
        c.button_hover = c.secondary_hover;
        c.button_active = c.secondary_active;
        c.button_secondary = c.secondary;
        c.button_secondary_foreground = c.secondary_foreground;
        c.button_secondary_hover = c.secondary_hover;
        c.button_secondary_active = c.secondary_active;

        c.accent = argb_to_hsla(palette.surface_container_high);
        c.accent_foreground = argb_to_hsla(palette.on_background);

        c.danger = argb_to_hsla(palette.error_container);
        c.danger_foreground = argb_to_hsla(palette.on_error_container);
        c.danger_hover = argb_to_hsla(palette.error);
        c.danger_active = argb_to_hsla(palette.error);
        c.button_danger = c.danger;
        c.button_danger_foreground = c.danger_foreground;
        c.button_danger_hover = c.danger_hover;
        c.button_danger_active = c.danger_active;

        c.popover = argb_to_hsla(palette.surface_container_high);
        c.popover_foreground = argb_to_hsla(palette.on_background);

        c.sidebar = argb_to_hsla(palette.surface_container_low);
        c.sidebar_foreground = argb_to_hsla(palette.on_background);
        c.sidebar_border = hairline_col;
        c.sidebar_accent = argb_to_hsla(palette.primary_container);
        c.sidebar_accent_foreground = argb_to_hsla(palette.on_primary_container);
        c.sidebar_primary = c.primary;
        c.sidebar_primary_foreground = c.primary_foreground;

        c.list = argb_to_hsla(palette.surface_container_low);
        c.list_hover = argb_to_hsla(palette.surface_container);
        c.list_active = argb_to_hsla(palette.primary_container);
        c.list_active_border = argb_alpha(palette.primary, 0.4);

        c.scrollbar = argb_alpha(palette.background, 0.0);
        c.scrollbar_thumb = argb_alpha(palette.on_background, 0.16);
        c.scrollbar_thumb_hover = argb_alpha(palette.on_background, 0.30);
    });
}

/// Registers the bundled Cinzel, Plus Jakarta Sans, and JetBrains Mono fonts into GPUI's text system.
pub fn register_bundled_fonts(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../../../assets/fonts/cinzel_bold.ttf")),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/plus_jakarta_sans_regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/plus_jakarta_sans_medium.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/plus_jakarta_sans_semibold.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/plus_jakarta_sans_bold.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/plus_jakarta_sans_extrabold.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/jetbrains_mono_regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/jetbrains_mono_medium.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/jetbrains_mono_semibold.ttf"
        )),
    ];
    let _ = cx.text_system().add_fonts(fonts);
}

// --- Exact 17 Theme Palettes from GestuThemes.kt & Theme.kt ---

pub const DARK_PALETTE: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFFE8_C879,
    on_primary: 0xFF26_1C04,
    primary_container: 0xFF3F_3214,
    on_primary_container: 0xFFF6_E2AE,
    secondary: 0xFF8D_D5F8,
    on_secondary: 0xFF00_344A,
    secondary_container: 0xFF16_3A4E,
    on_secondary_container: 0xFFCD_EBFB,
    tertiary: 0xFF8C_C4A1,
    on_tertiary: 0xFF0E_2618,
    tertiary_container: 0xFF1E_3D2B,
    on_tertiary_container: 0xFFCB_EAD6,
    background: 0xFF0B_0E14,
    on_background: 0xFFF2_F6FC,
    surface_variant: 0xFF2A_3346,
    surface_bright: 0xFF2E_3647,
    surface_container_lowest: 0xFF07_090D,
    surface_container_low: 0xFF11_1622,
    surface_container: 0xFF15_1B28,
    surface_container_high: 0xFF1A_2231,
    surface_container_highest: 0xFF23_2C3D,
    on_surface_variant: 0xFFBF_C9DA,
    outline: 0xFF7B_87A0,
    outline_variant: 0xFF23_2C3D,
    error: 0xFFFF_B4AB,
    on_error: 0xFF69_0005,
    error_container: 0xFF93_000A,
    on_error_container: 0xFFFF_DAD6,
};

pub const LIGHT_PALETTE: GestuPalette = GestuPalette {
    dark: false,
    primary: 0xFF6E_4D14,
    on_primary: 0xFFFF_F8ED,
    primary_container: 0xFFED_E0C4,
    on_primary_container: 0xFF2B_1C02,
    secondary: 0xFF1D_6A8E,
    on_secondary: 0xFFF2_FAFF,
    secondary_container: 0xFFD2_EAF6,
    on_secondary_container: 0xFF00_283B,
    tertiary: 0xFF2D_5439,
    on_tertiary: 0xFFF2_F8F3,
    tertiary_container: 0xFFCD_E3D2,
    on_tertiary_container: 0xFF0E_2415,
    background: 0xFFE6_E1D5,
    on_background: 0xFF1A_1713,
    surface_variant: 0xFFDA_D2C2,
    surface_bright: 0xFFF0_EDE5,
    surface_container_lowest: 0xFFDF_D9CB,
    surface_container_low: 0xFFED_E9DF,
    surface_container: 0xFFF0_EDE5,
    surface_container_high: 0xFFDC_D5C6,
    surface_container_highest: 0xFFD3_CBB9,
    on_surface_variant: 0xFF4A_4339,
    outline: 0xFF6E_6557,
    outline_variant: 0xFFD0_C8B8,
    error: 0xFF9E_1B1B,
    on_error: 0xFFFF_F0EF,
    error_container: 0xFFF6_C8C4,
    on_error_container: 0xFF3D_0606,
};

pub const FROST_IRON: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFF7A_D8FF,
    on_primary: 0xFF03_2030,
    primary_container: 0xFF12_4562,
    on_primary_container: 0xFFD0_F0FF,
    secondary: 0xFFC2_D8F0,
    on_secondary: 0xFF0E_2336,
    secondary_container: 0xFF1F_3347,
    on_secondary_container: 0xFFE2_EEFA,
    tertiary: 0xFF7C_F0D8,
    on_tertiary: 0xFF05_2B24,
    tertiary_container: 0xFF14_4B42,
    on_tertiary_container: 0xFFCF_FAF0,
    background: 0xFF09_111A,
    on_background: 0xFFEA_F1F8,
    surface_variant: 0xFF34_4456,
    surface_bright: 0xFF33_4659,
    surface_container_lowest: 0xFF05_0B11,
    surface_container_low: 0xFF0F_1A25,
    surface_container: 0xFF15_2230,
    surface_container_high: 0xFF1E_2E3F,
    surface_container_highest: 0xFF28_3A4E,
    on_surface_variant: 0xFFB8_C7D6,
    outline: 0xFF78_8FA6,
    outline_variant: 0xFF27_3748,
    error: 0xFFF2_ACA2,
    on_error: 0xFF43_110A,
    error_container: 0xFF6F_2B20,
    on_error_container: 0xFFF9_E0DC,
};

pub const EMBER_ASH: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFFFF_9F5A,
    on_primary: 0xFF33_1400,
    primary_container: 0xFF5A_2A08,
    on_primary_container: 0xFFFF_E1CA,
    secondary: 0xFFF2_A999,
    on_secondary: 0xFF36_150E,
    secondary_container: 0xFF3D_211B,
    on_secondary_container: 0xFFFC_E0DA,
    tertiary: 0xFFF2_C872,
    on_tertiary: 0xFF2E_1E02,
    tertiary_container: 0xFF4D_360C,
    on_tertiary_container: 0xFFFC_EBC4,
    background: 0xFF12_0E0D,
    on_background: 0xFFF2_ECE8,
    surface_variant: 0xFF47_3C37,
    surface_bright: 0xFF43_3731,
    surface_container_lowest: 0xFF0A_0807,
    surface_container_low: 0xFF19_1412,
    surface_container: 0xFF21_1B18,
    surface_container_high: 0xFF2B_2320,
    surface_container_highest: 0xFF36_2C28,
    on_surface_variant: 0xFFCC_BDBA,
    outline: 0xFF9C_857A,
    outline_variant: 0xFF38_2D29,
    error: 0xFFF2_ACA2,
    on_error: 0xFF43_110A,
    error_container: 0xFF6F_2B20,
    on_error_container: 0xFFF9_E0DC,
};

pub const SEIDR_VIOLET: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFFDB_9BFF,
    on_primary: 0xFF28_053E,
    primary_container: 0xFF4E_1C70,
    on_primary_container: 0xFFF5_DEFF,
    secondary: 0xFF8C_D6FA,
    on_secondary: 0xFF06_2538,
    secondary_container: 0xFF18_364A,
    on_secondary_container: 0xFFD4_F0FF,
    tertiary: 0xFFF5_9CC8,
    on_tertiary: 0xFF3A_0C24,
    tertiary_container: 0xFF59_1E3C,
    on_tertiary_container: 0xFFFC_D9EA,
    background: 0xFF0C_0A18,
    on_background: 0xFFEF_EAF6,
    surface_variant: 0xFF3E_3654,
    surface_bright: 0xFF3B_3254,
    surface_container_lowest: 0xFF07_0510,
    surface_container_low: 0xFF13_1024,
    surface_container: 0xFF1A_162F,
    surface_container_high: 0xFF23_1E3E,
    surface_container_highest: 0xFF2D_274E,
    on_surface_variant: 0xFFC2_B7D4,
    outline: 0xFF8C_7CA3,
    outline_variant: 0xFF31_294A,
    error: 0xFFF2_ACA2,
    on_error: 0xFF43_110A,
    error_container: 0xFF6F_2B20,
    on_error_container: 0xFFF9_E0DC,
};

pub const TIDE_SALT: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFF5C_E8C8,
    on_primary: 0xFF02_2920,
    primary_container: 0xFF0E_4F42,
    on_primary_container: 0xFFC6_FAF0,
    secondary: 0xFFE8_D196,
    on_secondary: 0xFF2C_2105,
    secondary_container: 0xFF3D_331B,
    on_secondary_container: 0xFFF8_ECC8,
    tertiary: 0xFF7E_D8F2,
    on_tertiary: 0xFF06_2633,
    tertiary_container: 0xFF14_4254,
    on_tertiary_container: 0xFFCF_F2FC,
    background: 0xFF07_1317,
    on_background: 0xFFE7_F0F2,
    surface_variant: 0xFF31_464D,
    surface_bright: 0xFF2F_4850,
    surface_container_lowest: 0xFF04_0C0F,
    surface_container_low: 0xFF0D_1B20,
    surface_container: 0xFF13_252C,
    surface_container_high: 0xFF1B_3139,
    surface_container_highest: 0xFF24_3F49,
    on_surface_variant: 0xFFB5_C7CC,
    outline: 0xFF70_8D96,
    outline_variant: 0xFF23_373E,
    error: 0xFFF2_ACA2,
    on_error: 0xFF43_110A,
    error_container: 0xFF6F_2B20,
    on_error_container: 0xFFF9_E0DC,
};

pub const BLOOD_BRONZE: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFFF5_8B96,
    on_primary: 0xFF3B_0810,
    primary_container: 0xFF5E_1B24,
    on_primary_container: 0xFFFF_D9DD,
    secondary: 0xFFE8_C178,
    on_secondary: 0xFF2D_1D02,
    secondary_container: 0xFF42_3115,
    on_secondary_container: 0xFFFA_E6BE,
    tertiary: 0xFFE5_B3A0,
    on_tertiary: 0xFF33_180E,
    tertiary_container: 0xFF4D_2B1F,
    on_tertiary_container: 0xFFF9_DFD5,
    background: 0xFF14_0A0D,
    on_background: 0xFFF0_E7E9,
    surface_variant: 0xFF4B_373C,
    surface_bright: 0xFF46_3237,
    surface_container_lowest: 0xFF0B_0507,
    surface_container_low: 0xFF1C_1013,
    surface_container: 0xFF24_161A,
    surface_container_high: 0xFF30_1E23,
    surface_container_highest: 0xFF3D_272D,
    on_surface_variant: 0xFFCC_B9BE,
    outline: 0xFF98_7C84,
    outline_variant: 0xFF3C_292E,
    error: 0xFFFF_B4AB,
    on_error: 0xFF54_0A0A,
    error_container: 0xFF7A_1D1D,
    on_error_container: 0xFFFF_DAD6,
};

pub const BIRCH_SAGE: GestuPalette = GestuPalette {
    dark: false,
    primary: 0xFF1B_5E38,
    on_primary: 0xFFF2_FAF5,
    primary_container: 0xFFC2_E6CF,
    on_primary_container: 0xFF06_2614,
    secondary: 0xFF7A_4428,
    on_secondary: 0xFFFF_F5F0,
    secondary_container: 0xFFEC_D6C8,
    on_secondary_container: 0xFF2E_1406,
    tertiary: 0xFF1E_5A63,
    on_tertiary: 0xFFF0_F9FA,
    tertiary_container: 0xFFC3_E2E7,
    on_tertiary_container: 0xFF06_2328,
    background: 0xFFE2_EAE0,
    on_background: 0xFF13_1D15,
    surface_variant: 0xFFD1_DCD0,
    surface_bright: 0xFFED_F3EB,
    surface_container_lowest: 0xFFDA_E4D8,
    surface_container_low: 0xFFE9_F0E7,
    surface_container: 0xFFED_F3EB,
    surface_container_high: 0xFFD7_E1D5,
    surface_container_highest: 0xFFCC_D7C9,
    on_surface_variant: 0xFF3A_473C,
    outline: 0xFF5B_6B5D,
    outline_variant: 0xFFBF_CCBF,
    error: 0xFF9E_1B1B,
    on_error: 0xFFFF_F0EF,
    error_container: 0xFFF6_C8C4,
    on_error_container: 0xFF3D_0606,
};

pub const LINEN_COBALT: GestuPalette = GestuPalette {
    dark: false,
    primary: 0xFF1E_49B8,
    on_primary: 0xFFF4_F7FF,
    primary_container: 0xFFCB_D9FA,
    on_primary_container: 0xFF08_1B52,
    secondary: 0xFF7A_4A14,
    on_secondary: 0xFFFF_F7EE,
    secondary_container: 0xFFED_E0CC,
    on_secondary_container: 0xFF2C_1802,
    tertiary: 0xFF19_5E63,
    on_tertiary: 0xFFF0_FAFA,
    tertiary_container: 0xFFC2_E4E6,
    on_tertiary_container: 0xFF05_2426,
    background: 0xFFE4_E7EE,
    on_background: 0xFF14_1821,
    surface_variant: 0xFFD4_DAE5,
    surface_bright: 0xFFEE_F1F6,
    surface_container_lowest: 0xFFDC_E1EA,
    surface_container_low: 0xFFE9_EDF3,
    surface_container: 0xFFEE_F1F6,
    surface_container_high: 0xFFD8_DEE8,
    surface_container_highest: 0xFFCD_D4E0,
    on_surface_variant: 0xFF3C_4352,
    outline: 0xFF5C_6475,
    outline_variant: 0xFFC0_C8D6,
    error: 0xFF9E_1B1B,
    on_error: 0xFFFF_F0EF,
    error_container: 0xFFF6_C8C4,
    on_error_container: 0xFF3D_0606,
};

pub const LANTERN_SLATE: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFFF0_D88C,
    on_primary: 0xFF29_2004,
    primary_container: 0xFF47_3E20,
    on_primary_container: 0xFFFA_F0CB,
    secondary: 0xFFBC_C5D4,
    on_secondary: 0xFF18_1D26,
    secondary_container: 0xFF26_2B36,
    on_secondary_container: 0xFFE5_EAF2,
    tertiary: 0xFF86_D4A4,
    on_tertiary: 0xFF09_2917,
    tertiary_container: 0xFF1B_472E,
    on_tertiary_container: 0xFFC8_F2D8,
    background: 0xFF10_1114,
    on_background: 0xFFEE_ECE5,
    surface_variant: 0xFF3A_3C42,
    surface_bright: 0xFF38_3A40,
    surface_container_lowest: 0xFF08_090B,
    surface_container_low: 0xFF16_171B,
    surface_container: 0xFF1C_1E23,
    surface_container_high: 0xFF25_272D,
    surface_container_highest: 0xFF2F_3239,
    on_surface_variant: 0xFFC5_C3BC,
    outline: 0xFF8D_8D87,
    outline_variant: 0xFF2C_2E34,
    error: 0xFFFF_B4AB,
    on_error: 0xFF69_0005,
    error_container: 0xFF93_000A,
    on_error_container: 0xFFFF_DAD6,
};

pub const LINUX_TERMINAL: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFF5C_E88B,
    on_primary: 0xFF03_2910,
    primary_container: 0xFF12_4D27,
    on_primary_container: 0xFFC8_FAD7,
    secondary: 0xFFF0_B866,
    on_secondary: 0xFF2E_1B02,
    secondary_container: 0xFF42_3015,
    on_secondary_container: 0xFFFC_E6C2,
    tertiary: 0xFF78_D6F5,
    on_tertiary: 0xFF05_2430,
    tertiary_container: 0xFF14_4254,
    on_tertiary_container: 0xFFCF_F1FC,
    background: 0xFF0B_100D,
    on_background: 0xFFE8_F2EB,
    surface_variant: 0xFF2F_4035,
    surface_bright: 0xFF2D_4034,
    surface_container_lowest: 0xFF06_0A08,
    surface_container_low: 0xFF11_1814,
    surface_container: 0xFF17_211B,
    surface_container_high: 0xFF1F_2C24,
    surface_container_highest: 0xFF29_382F,
    on_surface_variant: 0xFFB6_C9BC,
    outline: 0xFF74_8F7E,
    outline_variant: 0xFF25_352B,
    error: 0xFFFF_9E99,
    on_error: 0xFF4A_0A08,
    error_container: 0xFF75_1F1C,
    on_error_container: 0xFFFF_DAD8,
};

pub const LINUX_UBUNTU: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFFF7_8C56,
    on_primary: 0xFF33_1202,
    primary_container: 0xFF5E_280E,
    on_primary_container: 0xFFFF_DFCF,
    secondary: 0xFFD9_A8E2,
    on_secondary: 0xFF2E_0F36,
    secondary_container: 0xFF42_224A,
    on_secondary_container: 0xFFF5_DFFA,
    tertiary: 0xFF7C_D9A3,
    on_tertiary: 0xFF06_2916,
    tertiary_container: 0xFF16_4A2D,
    on_tertiary_container: 0xFFC8_F5DA,
    background: 0xFF16_0E15,
    on_background: 0xFFF2_EAF1,
    surface_variant: 0xFF47_3745,
    surface_bright: 0xFF44_3342,
    surface_container_lowest: 0xFF0D_080C,
    surface_container_low: 0xFF1E_141D,
    surface_container: 0xFF26_1A25,
    surface_container_high: 0xFF30_222F,
    surface_container_highest: 0xFF3C_2B3B,
    on_surface_variant: 0xFFCB_BBC9,
    outline: 0xFF94_7D92,
    outline_variant: 0xFF3B_2B3A,
    error: 0xFFFF_A8A3,
    on_error: 0xFF4A_0B08,
    error_container: 0xFF75_211D,
    on_error_container: 0xFFFF_DCD9,
};

pub const APPLE_LIGHT: GestuPalette = GestuPalette {
    dark: false,
    primary: 0xFF00_57B8,
    on_primary: 0xFFF4_F8FF,
    primary_container: 0xFFCB_E0FC,
    on_primary_container: 0xFF00_1C42,
    secondary: 0xFF45_5066,
    on_secondary: 0xFFF4_F6FA,
    secondary_container: 0xFFD6_DCE8,
    on_secondary_container: 0xFF14_1B29,
    tertiary: 0xFF16_683A,
    on_tertiary: 0xFFF2_FAF5,
    tertiary_container: 0xFFC5_E8D2,
    on_tertiary_container: 0xFF04_2613,
    background: 0xFFE4_E7EC,
    on_background: 0xFF12_151C,
    surface_variant: 0xFFD5_DAE2,
    surface_bright: 0xFFEC_EFF3,
    surface_container_lowest: 0xFFDC_E0E7,
    surface_container_low: 0xFFE9_ECF0,
    surface_container: 0xFFEC_EFF3,
    surface_container_high: 0xFFD9_DEE6,
    surface_container_highest: 0xFFCE_D4DE,
    on_surface_variant: 0xFF3D_4452,
    outline: 0xFF5D_6575,
    outline_variant: 0xFFC2_C8D4,
    error: 0xFFB0_1C1C,
    on_error: 0xFFFF_F2F2,
    error_container: 0xFFF8_CCC9,
    on_error_container: 0xFF40_0606,
};

pub const APPLE_DARK: GestuPalette = GestuPalette {
    dark: true,
    primary: 0xFF64_B2FF,
    on_primary: 0xFF02_2040,
    primary_container: 0xFF12_3F70,
    on_primary_container: 0xFFD4_E9FF,
    secondary: 0xFFBC_C5D4,
    on_secondary: 0xFF19_202B,
    secondary_container: 0xFF28_2E38,
    on_secondary_container: 0xFFE5_EAF2,
    tertiary: 0xFF62_E08E,
    on_tertiary: 0xFF03_2912,
    tertiary_container: 0xFF12_4A27,
    on_tertiary_container: 0xFFC8_F7D8,
    background: 0xFF11_1215,
    on_background: 0xFFF0_F2F6,
    surface_variant: 0xFF35_3840,
    surface_bright: 0xFF34_3740,
    surface_container_lowest: 0xFF0A_0B0D,
    surface_container_low: 0xFF18_191D,
    surface_container: 0xFF1F_2026,
    surface_container_high: 0xFF28_2A32,
    surface_container_highest: 0xFF32_353F,
    on_surface_variant: 0xFFC0_C5D0,
    outline: 0xFF83_8A99,
    outline_variant: 0xFF2D_3038,
    error: 0xFFFF_9C94,
    on_error: 0xFF4D_0905,
    error_container: 0xFF78_1C17,
    on_error_container: 0xFFFF_DBD8,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_17_themes_resolve_valid_palettes() {
        assert_eq!(ThemeMode::ALL.len(), 17);
        for mode in ThemeMode::ALL {
            let p_dark = palette_for(
                *mode,
                CanvasBackground::default(),
                "",
                "#64B2FF",
                "#7CE8B4",
                "#10131A",
                true,
            );
            let p_light = palette_for(
                *mode,
                CanvasBackground::default(),
                "",
                "#64B2FF",
                "#7CE8B4",
                "#F5F7FA",
                false,
            );
            assert_ne!(p_dark.primary, 0);
            assert_ne!(p_light.primary, 0);
            assert_ne!(p_dark.surface_container_lowest, 0);
            assert_ne!(p_light.surface_container_lowest, 0);
            assert_ne!(p_dark.tertiary_container, 0);
            assert_ne!(p_dark.on_tertiary_container, 0);
            assert_ne!(p_dark.surface_bright, 0);
            assert_ne!(p_dark.surface_variant, 0);
            assert!(
                contrast_ratio(
                    relative_luminance(p_dark.on_tertiary_container),
                    relative_luminance(p_dark.tertiary_container),
                ) >= 4.5,
                "tertiary container contrast failed for {:?}",
                mode
            );
            assert_ne!(p_dark.background, p_dark.on_background);
            assert_ne!(p_light.background, p_light.on_background);
            if *mode == ThemeMode::System {
                assert!(p_dark.dark);
                assert!(!p_light.dark);
            }
            if *mode == ThemeMode::OledBlack {
                assert_eq!(p_dark.background, 0xFF00_0000);
                assert_eq!(p_dark.surface_container_lowest, 0xFF00_0000);
                assert!(p_dark.is_oled());
            }
        }
    }

    #[test]
    fn all_7_canvas_backgrounds_produce_palettes() {
        assert_eq!(CanvasBackground::ALL.len(), 7);
        for canvas in CanvasBackground::ALL {
            let pal = palette_for(
                ThemeMode::Dark,
                *canvas,
                "#182230",
                "#64B2FF",
                "#7CE8B4",
                "#10131A",
                true,
            );
            assert!(
                contrast_ratio(
                    relative_luminance(pal.on_background),
                    relative_luminance(pal.background),
                ) >= 4.5
            );
        }
    }

    #[test]
    fn custom_palette_enforces_wcag_aa_contrast() {
        // Worst-case low-contrast inputs: black primary on black bg, white primary on white bg, mid-gray
        for (p_hex, s_hex, bg_hex) in [
            ("#050505", "#111111", "#000000"),
            ("#FAFAFA", "#F0F0F0", "#FFFFFF"),
            ("#808080", "#7A7A7A", "#1E222A"),
        ] {
            let pal = custom_palette_from_hex(p_hex, s_hex, bg_hex);
            let bg_vs_fg = contrast_ratio(
                relative_luminance(pal.on_background),
                relative_luminance(pal.background),
            );
            let primary_vs_bg = contrast_ratio(
                relative_luminance(pal.primary),
                relative_luminance(pal.background),
            );
            let on_primary_vs_primary = contrast_ratio(
                relative_luminance(pal.on_primary),
                relative_luminance(pal.primary),
            );
            assert!(bg_vs_fg >= 4.5, "bg contrast {bg_vs_fg} for {bg_hex}");
            assert!(
                primary_vs_bg >= 4.5,
                "primary contrast {primary_vs_bg} for {p_hex} on {bg_hex}"
            );
            assert!(
                on_primary_vs_primary >= 4.5,
                "on_primary contrast {on_primary_vs_primary}"
            );
        }
    }

    #[test]
    fn lerp_lighten_darken_bounds() {
        let gold = DARK_PALETTE.primary;
        let frost = DARK_PALETTE.secondary;

        // Exact endpoints and clamping
        assert_eq!(lerp_argb(gold, frost, 0.0), gold);
        assert_eq!(lerp_argb(gold, frost, 1.0), frost);
        assert_eq!(lerp_argb(gold, frost, -0.5), gold);
        assert_eq!(lerp_argb(gold, frost, 1.5), frost);

        // Midpoint preserves opaque alpha and stays between endpoints
        let mid = lerp_argb(0xFF00_0000, 0xFFFF_FFFF, 0.5);
        assert_eq!(mid >> 24, 0xFF);
        assert_eq!(mid, 0xFF80_8080);

        // Lighten / darken endpoints & luminance monotonicity
        assert_eq!(lighten_argb(gold, 0.0), gold);
        assert_eq!(lighten_argb(gold, 1.0), 0xFFFF_FFFF);
        assert_eq!(darken_argb(gold, 0.0), gold);
        assert_eq!(darken_argb(gold, 1.0), 0xFF00_0000);

        let lighter = lighten_argb(gold, 0.25);
        let darker = darken_argb(gold, 0.25);
        assert!(relative_luminance(lighter) > relative_luminance(gold));
        assert!(relative_luminance(darker) < relative_luminance(gold));
        assert_eq!(lighter >> 24, 0xFF);
        assert_eq!(darker >> 24, 0xFF);
    }
}
