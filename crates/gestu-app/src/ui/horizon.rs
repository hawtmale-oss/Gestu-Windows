//! Home, in the Horizon design (ported from Android's `HorizonScene` / `HorizonHome`).
//!
//! The scene is one artwork — glow, rising sun, glint, horizon line, halo, sea and three
//! reflection bars — drawn in its own 390 × 184 design space and scaled to the width it is given.
//! UI flows below it, never between its parts.
//!
//! Each frame is rasterized directly to an antialiased 2× RGBA pixel buffer and encoded as PNG
//! (`ImageFormat::Png`) so GPUI renders every radial glow, gradient, rounded cap, and horizontal
//! alpha edge-fade identically on both dark and light canvases without relying on SVG `<mask>`.

use crate::turn_runtime::lock_recover;
use std::fmt::Write as _;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder as _};

use crate::theme::GestuPalette;

const DESIGN_WIDTH: f32 = 390.0;
const DESIGN_HEIGHT: f32 = 184.0;
const HORIZON_Y: f32 = 124.0;
const LINE_HEIGHT: f32 = 6.0;

/// 2× raster resolution matching the 390 × 184 design space.
const SCENE_PX_W: u32 = 780;
const SCENE_PX_H: u32 = 368;

const GLOW_RADIUS: f32 = 124.0;
const GLOW_STRETCH: f32 = 1.6;
const GLOW_CORE_ALPHA: f32 = 0.40;
const GLOW_MID_STOP: f32 = 0.5;
const GLOW_MID_ALPHA: f32 = 0.10;

const SUN_RADIUS: f32 = 84.0;
const SUN_MID_STOP: f32 = 0.72;
const SUN_LIGHT_MIX: f32 = 0.45;
const SUN_DEEP_MIX: f32 = 0.12;

const GLINT_RADIUS: f32 = 80.0;
const GLINT_WIDTH: f32 = 3.0;
const GLINT_ALPHA: f32 = 0.58;
const GLINT_MIX: f32 = 0.82;
const GLINT_START_DEGREES: f32 = 208.5;
const GLINT_SWEEP_DEGREES: f32 = 45.8;

const LINE_LIGHT_MIX: f32 = 0.55;
const LINE_FROST_MIX: f32 = 0.35;
const LINE_EDGE_ALPHA: f32 = 0.15;
const LINE_SHOULDER: f32 = 0.18;
const HALO_REACH: f32 = 14.0;
const HALO_ALPHA: f32 = 0.24;
const SEA_ALPHA: f32 = 0.10;

const BAR_HEIGHT: f32 = 7.0;
const BAR_START_WIDTH: f32 = 0.6;

/// `(y_top, width, alpha)` of the three reflection bars, top to bottom.
const REFLECTION: [(f32, f32, f32); 3] = [
    (139.0, 200.0, 0.55),
    (155.0, 140.0, 0.36),
    (171.0, 90.0, 0.20),
];

/// The widest the scene grows, so a wide window keeps a sun rather than a dome.
pub const SCENE_MAX_WIDTH: f32 = 520.0;

/// The rise lasts this long; the bars follow on a stagger.
const RISE_MS: f32 = 900.0;
const BAR_LEAD_MS: f32 = 180.0;
const BAR_STAGGER_MS: f32 = 60.0;
const BAR_MS: f32 = 650.0;
/// Animation frames rendered for the rise (the last one is the settled scene).
const FRAMES: usize = 22;
/// Start the entrance slightly past zero so the golden sun is immediately visible on frame 0
/// while still gliding up smoothly to its settled height.
const INITIAL_VISIBLE_MS: f32 = 240.0;

#[derive(Clone, Copy)]
struct Rgb(f32, f32, f32);

impl Rgb {
    fn from_argb(argb: u32) -> Self {
        Rgb(
            ((argb >> 16) & 0xFF) as f32 / 255.0,
            ((argb >> 8) & 0xFF) as f32 / 255.0,
            (argb & 0xFF) as f32 / 255.0,
        )
    }

    fn lerp(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        Rgb(
            self.0 + (other.0 - self.0) * t,
            self.1 + (other.1 - self.1) * t,
            self.2 + (other.2 - self.2) * t,
        )
    }

    #[allow(dead_code)]
    fn hex(self) -> String {
        let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", c(self.0), c(self.1), c(self.2))
    }
}

const WHITE: Rgb = Rgb(1.0, 1.0, 1.0);
const BLACK: Rgb = Rgb(0.0, 0.0, 0.0);

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// A slight overshoot, like the phone's spatial spring.
fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 1.20158;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Premultiplied Porter-Duff source-over composite.
#[inline]
fn over(dst: &mut [f32; 4], rgb: Rgb, alpha: f32) {
    if alpha <= 0.0001 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    dst[0] = rgb.0 * a + dst[0] * inv;
    dst[1] = rgb.1 * a + dst[1] * inv;
    dst[2] = rgb.2 * a + dst[2] * inv;
    dst[3] = a + dst[3] * inv;
}

fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height / 4) as usize);
    let encoder = PngEncoder::new_with_quality(
        Cursor::new(&mut out),
        CompressionType::Fast,
        FilterType::Sub,
    );
    let _ = encoder.write_image(rgba, width, height, ExtendedColorType::Rgba8);
    out
}

/// Rasterizes the Horizon sunrise artwork into an antialiased RGBA8 buffer.
pub fn render_scene_rgba(
    palette: &GestuPalette,
    rise: f32,
    bars: [f32; 3],
    width: u32,
    height: u32,
) -> Vec<u8> {
    let primary = Rgb::from_argb(palette.primary);
    let secondary = Rgb::from_argb(palette.secondary);
    let on_surface = Rgb::from_argb(palette.on_background);

    let glow = primary;
    let sun_light = primary.lerp(WHITE, SUN_LIGHT_MIX);
    let sun = primary;
    let sun_deep = primary.lerp(BLACK, SUN_DEEP_MIX);
    let glint = primary.lerp(WHITE, GLINT_MIX);
    let line = secondary.lerp(on_surface, LINE_FROST_MIX);
    let line_light = line.lerp(WHITE, LINE_LIGHT_MIX);
    let reflection = primary;

    let cx = DESIGN_WIDTH * 0.5;
    let sun_cy = HORIZON_Y + (1.0 - rise) * SUN_RADIUS;
    let sun_top = sun_cy - SUN_RADIUS;
    let glow_rx = GLOW_RADIUS * GLOW_STRETCH;
    let glow_ry = GLOW_RADIUS;
    let glow_scale = if palette.dark { 1.0 } else { 1.12 };
    let sea_scale = if palette.dark { 1.0 } else { 1.25 };
    let glow_rise = rise.clamp(0.35, 1.05);

    let glint_end_deg = GLINT_START_DEGREES + GLINT_SWEEP_DEGREES;
    let g0_rad = GLINT_START_DEGREES.to_radians();
    let g1_rad = glint_end_deg.to_radians();
    let gx0 = cx + GLINT_RADIUS * g0_rad.cos();
    let gy0 = sun_cy + GLINT_RADIUS * g0_rad.sin();
    let gx1 = cx + GLINT_RADIUS * g1_rad.cos();
    let gy1 = sun_cy + GLINT_RADIUS * g1_rad.sin();
    let glint_half_w = GLINT_WIDTH * 0.5;

    let line_r = LINE_HEIGHT * 0.5;
    let line_half_span = (DESIGN_WIDTH * 0.5 - line_r).max(0.0);
    let shoulder_end = 1.0 - LINE_SHOULDER;

    // Precompute active reflection bars: (cy, half_span, radius, alpha)
    let bar_r = BAR_HEIGHT * 0.5;
    let active_bars: [(f32, f32, f32); 3] = [0, 1, 2].map(|i| {
        let (y_top, base_w, base_alpha) = REFLECTION[i];
        let p = bars[i].clamp(0.0, 1.0);
        let w = base_w * (BAR_START_WIDTH + (1.0 - BAR_START_WIDTH) * p);
        (y_top + bar_r, (w * 0.5 - bar_r).max(0.0), base_alpha * p)
    });

    let sx = DESIGN_WIDTH / width as f32;
    let sy = DESIGN_HEIGHT / height as f32;
    let aa = sx.max(sy) * 1.15;

    let mut buf = vec![0u8; (width * height * 4) as usize];

    for py in 0..height {
        let y = (py as f32 + 0.5) * sy;
        let sky_cov = ((HORIZON_Y - y) / sy + 0.5).clamp(0.0, 1.0);
        let sea_cov = ((y - HORIZON_Y) / sy + 0.5).clamp(0.0, 1.0);
        let dy_horizon = y - HORIZON_Y;
        let dy_horizon_abs = dy_horizon.abs();
        let dy_sun = y - sun_cy;
        let dy_sun_sq = dy_sun * dy_sun;

        // Precompute vertical sun gradient color for this row
        let sun_row_col = {
            let t = ((y - sun_top) / SUN_RADIUS).clamp(0.0, 1.0);
            if t <= SUN_MID_STOP {
                sun_light.lerp(sun, t / SUN_MID_STOP)
            } else {
                sun.lerp(sun_deep, (t - SUN_MID_STOP) / (1.0 - SUN_MID_STOP))
            }
        };

        // Precompute vertical sea & halo weights for this row
        let sea_t = (dy_horizon / (DESIGN_HEIGHT - HORIZON_Y)).clamp(0.0, 1.0);
        let sea_base_a = SEA_ALPHA * sea_scale * (1.0 - sea_t) * sea_cov;
        let halo_a = if dy_horizon_abs < HALO_REACH {
            let k = 1.0 - dy_horizon_abs / HALO_REACH;
            HALO_ALPHA * k * k
        } else {
            0.0
        };
        let in_line_band = dy_horizon_abs <= line_r + aa;
        let row_offset = (py * width * 4) as usize;

        for px in 0..width {
            let x = (px as f32 + 0.5) * sx;
            let u = x / DESIGN_WIDTH;
            let edge_fade = smoothstep(0.0, 0.16, u) * smoothstep(0.0, 0.16, 1.0 - u);
            if edge_fade <= 0.0005 {
                continue;
            }

            let dx_center = x - cx;
            let mut acc = [0.0f32; 4];

            // 1. Sky layer (clipped cleanly above HORIZON_Y): glow, sun disc, warm glint arc
            if sky_cov > 0.0 {
                // Soft radial golden sky glow
                let gx = dx_center / glow_rx;
                let gy = dy_horizon / glow_ry;
                let gd2 = gx * gx + gy * gy;
                if gd2 < 1.0 {
                    let gd = gd2.sqrt();
                    let ga = if gd <= GLOW_MID_STOP {
                        let k = gd / GLOW_MID_STOP;
                        GLOW_CORE_ALPHA + (GLOW_MID_ALPHA - GLOW_CORE_ALPHA) * k
                    } else {
                        let k = (gd - GLOW_MID_STOP) / (1.0 - GLOW_MID_STOP);
                        GLOW_MID_ALPHA * (1.0 - k)
                    };
                    over(&mut acc, glow, ga * glow_scale * glow_rise * sky_cov);
                }

                // Rising sun disc + curved rim glint
                let d2 = dx_center * dx_center + dy_sun_sq;
                let sun_bound = SUN_RADIUS + aa;
                if d2 <= sun_bound * sun_bound {
                    let dist = d2.sqrt();
                    let disc_cov = ((SUN_RADIUS - dist) / aa + 0.5).clamp(0.0, 1.0) * sky_cov;
                    if disc_cov > 0.0 {
                        over(&mut acc, sun_row_col, disc_cov);
                    }

                    // Curved warm glint arc near top-left rim
                    if (dist - GLINT_RADIUS).abs() <= glint_half_w + aa + 1.5 {
                        let mut deg = dy_sun.atan2(dx_center).to_degrees();
                        if deg < 0.0 {
                            deg += 360.0;
                        }
                        let arc_dist = if (GLINT_START_DEGREES..=glint_end_deg).contains(&deg) {
                            (dist - GLINT_RADIUS).abs()
                        } else {
                            let d0 = (x - gx0).hypot(y - gy0);
                            let d1 = (x - gx1).hypot(y - gy1);
                            d0.min(d1)
                        };
                        let glint_cov =
                            ((glint_half_w - arc_dist) / aa + 0.5).clamp(0.0, 1.0) * sky_cov;
                        if glint_cov > 0.0 {
                            over(&mut acc, glint, glint_cov * GLINT_ALPHA);
                        }
                    }
                }
            }

            // 2. Sea reflection wash below HORIZON_Y
            if sea_base_a > 0.0 {
                let shimmer = (-(dx_center / 115.0).powi(2)).exp();
                let a = sea_base_a * (0.72 + 0.65 * shimmer);
                over(&mut acc, reflection, a);
            }

            // 3. Soft horizontal horizon halo
            if halo_a > 0.0 {
                let center_boost = 0.65 + 0.35 * (-(dx_center / 145.0).powi(2)).exp();
                over(&mut acc, line_light, halo_a * center_boost);
            }

            // 4. Crisp luminous frosted horizon line (rounded capsule)
            if in_line_band {
                let lx = (dx_center.abs() - line_half_span).max(0.0);
                let ldist = lx.hypot(dy_horizon_abs) - line_r;
                let line_cov = (-ldist / aa + 0.5).clamp(0.0, 1.0);
                if line_cov > 0.0 {
                    let (lcol, lalpha) = if u < LINE_SHOULDER {
                        let k = u / LINE_SHOULDER;
                        (line, LINE_EDGE_ALPHA + (1.0 - LINE_EDGE_ALPHA) * k)
                    } else if u < 0.5 {
                        let k = (u - LINE_SHOULDER) / (0.5 - LINE_SHOULDER);
                        (line.lerp(line_light, k), 1.0)
                    } else if u <= shoulder_end {
                        let k = (u - 0.5) / (shoulder_end - 0.5);
                        (line_light.lerp(line, k), 1.0)
                    } else {
                        let k = (u - shoulder_end) / (1.0 - shoulder_end);
                        (line, 1.0 - (1.0 - LINE_EDGE_ALPHA) * k)
                    };
                    over(&mut acc, lcol, line_cov * lalpha);
                }
            }

            // 5. Three staggered pill-shaped reflection bars below the horizon
            if sea_cov > 0.0 {
                for &(bar_cy, half_span, bar_a) in &active_bars {
                    if bar_a <= 0.001 {
                        continue;
                    }
                    let dy_b = (y - bar_cy).abs();
                    if dy_b > bar_r + aa {
                        continue;
                    }
                    let dx_b = (dx_center.abs() - half_span).max(0.0);
                    let dist = dx_b.hypot(dy_b) - bar_r;
                    let cov = (-dist / aa + 0.5).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        over(&mut acc, reflection, cov * bar_a);
                    }
                }
            }

            // 6. Smooth horizontal edge fade so the artwork melts into dark & light canvases
            let final_a = (acc[3] * edge_fade).clamp(0.0, 1.0);
            if final_a > 0.001 {
                let inv_a = 1.0 / acc[3].max(0.0001);
                let r = (acc[0] * inv_a).clamp(0.0, 1.0);
                let g = (acc[1] * inv_a).clamp(0.0, 1.0);
                let b = (acc[2] * inv_a).clamp(0.0, 1.0);
                let idx = row_offset + (px * 4) as usize;
                buf[idx] = (r * 255.0).round() as u8;
                buf[idx + 1] = (g * 255.0).round() as u8;
                buf[idx + 2] = (b * 255.0).round() as u8;
                buf[idx + 3] = (final_a * 255.0).round() as u8;
            }
        }
    }

    buf
}

/// Encodes one Horizon sunrise frame as a lossless RGBA PNG for GPUI's `img()` pipeline.
pub fn scene_png(palette: &GestuPalette, rise: f32, bars: [f32; 3]) -> Vec<u8> {
    let rgba = render_scene_rgba(palette, rise, bars, SCENE_PX_W, SCENE_PX_H);
    encode_rgba_png(&rgba, SCENE_PX_W, SCENE_PX_H)
}

/// Renders a compact circular Horizon sun-over-water emblem as a 128×128 PNG (used in Onboarding).
pub fn emblem_png(palette: &GestuPalette) -> Arc<gpui_kit::Image> {
    static EMBLEM_CACHE: Mutex<Option<(u64, Arc<gpui_kit::Image>)>> = Mutex::new(None);
    let key = palette_key(palette);
    let mut guard = lock_recover(&EMBLEM_CACHE);
    if let Some((k, img)) = guard.as_ref()
        && *k == key
    {
        return Arc::clone(img);
    }

    const SZ: u32 = 128;
    let primary = Rgb::from_argb(palette.primary);
    let secondary = Rgb::from_argb(palette.secondary);
    let surface = Rgb::from_argb(palette.surface_container);
    let on_bg = Rgb::from_argb(palette.on_background);
    let sun_light = primary.lerp(WHITE, 0.48);
    let line_col = secondary.lerp(on_bg, 0.30).lerp(WHITE, 0.35);

    let center = SZ as f32 * 0.5;
    let disc_r = center - 4.0;
    let horizon_y = SZ as f32 * 0.62;
    let sun_r = SZ as f32 * 0.24;
    let mut buf = vec![0u8; (SZ * SZ * 4) as usize];

    for py in 0..SZ {
        let y = py as f32 + 0.5;
        for px in 0..SZ {
            let x = px as f32 + 0.5;
            let dx = x - center;
            let dy = y - center;
            let d = dx.hypot(dy);
            let disc_cov = (disc_r - d + 0.5).clamp(0.0, 1.0);
            let ring_dist = (d - disc_r).abs();
            let ring_cov = (1.1 - ring_dist).clamp(0.0, 1.0);
            if disc_cov <= 0.0 && ring_cov <= 0.0 {
                continue;
            }

            let mut acc = [0.0f32; 4];
            if disc_cov > 0.0 {
                over(&mut acc, surface, disc_cov);

                // Warm glow above horizon
                if y <= horizon_y + 1.0 {
                    let sky_cov = (horizon_y - y + 0.5).clamp(0.0, 1.0);
                    let gd = (dx / (sun_r * 2.1)).hypot((y - horizon_y) / (sun_r * 1.9));
                    if gd < 1.0 {
                        over(&mut acc, primary, 0.38 * (1.0 - gd) * sky_cov * disc_cov);
                    }
                    let sd = dx.hypot(y - horizon_y);
                    let scov = (sun_r - sd + 0.5).clamp(0.0, 1.0) * sky_cov * disc_cov;
                    if scov > 0.0 {
                        let t = ((y - (horizon_y - sun_r)) / sun_r).clamp(0.0, 1.0);
                        over(&mut acc, sun_light.lerp(primary, t), scov);
                    }
                }

                // Horizon line
                let line_dy = (y - horizon_y).abs();
                if line_dy < 3.5 {
                    let lspan = disc_r * 0.72;
                    let lx = (dx.abs() - lspan).max(0.0);
                    let lcov = (1.9 - lx.hypot(line_dy)).clamp(0.0, 1.0) * disc_cov;
                    over(&mut acc, line_col, lcov);
                }

                // Two reflection pills below horizon
                for &(ry, rw, ra) in &[
                    (horizon_y + 9.0, 22.0, 0.65),
                    (horizon_y + 17.5, 13.0, 0.38),
                ] {
                    let rdx = (dx.abs() - rw).max(0.0);
                    let rdy = (y - ry).abs();
                    let rcov = (2.1 - rdx.hypot(rdy)).clamp(0.0, 1.0) * disc_cov;
                    over(&mut acc, primary, rcov * ra);
                }
            }

            // Subtle gold rim
            if ring_cov > 0.0 {
                over(&mut acc, primary, ring_cov * 0.48);
            }

            if acc[3] > 0.001 {
                let inv = 1.0 / acc[3];
                let idx = ((py * SZ + px) * 4) as usize;
                buf[idx] = ((acc[0] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                buf[idx + 1] = ((acc[1] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                buf[idx + 2] = ((acc[2] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                buf[idx + 3] = (acc[3].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
    }

    let png = encode_rgba_png(&buf, SZ, SZ);
    let image = Arc::new(gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, png));
    *guard = Some((key, Arc::clone(&image)));
    image
}

/// The scene as SVG at the given rise (0 = sun below the line, 1 = risen) and bar progress.
/// Retained as a reference vector export; runtime UI renders via [`scene_png`].
#[allow(dead_code)]
pub fn scene_svg(palette: &GestuPalette, rise: f32, bars: [f32; 3]) -> String {
    let primary = Rgb::from_argb(palette.primary);
    let secondary = Rgb::from_argb(palette.secondary);
    let on_surface = Rgb::from_argb(palette.on_background);

    let glow = primary;
    let sun_light = primary.lerp(WHITE, SUN_LIGHT_MIX);
    let sun = primary;
    let sun_deep = primary.lerp(BLACK, SUN_DEEP_MIX);
    let glint = primary.lerp(WHITE, GLINT_MIX);
    let line = secondary.lerp(on_surface, LINE_FROST_MIX);
    let line_light = line.lerp(WHITE, LINE_LIGHT_MIX);
    let reflection = primary;

    let cx = DESIGN_WIDTH / 2.0;
    let sun_cy = HORIZON_Y + (1.0 - rise) * SUN_RADIUS;

    let point = |deg: f32| {
        let r = deg.to_radians();
        (cx + GLINT_RADIUS * r.cos(), sun_cy + GLINT_RADIUS * r.sin())
    };
    let (gx0, gy0) = point(GLINT_START_DEGREES);
    let (gx1, gy1) = point(GLINT_START_DEGREES + GLINT_SWEEP_DEGREES);

    let mut s = String::with_capacity(4096);
    let _ = write!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {DESIGN_WIDTH} {DESIGN_HEIGHT}">"#,
        w = DESIGN_WIDTH * 2.0,
        h = DESIGN_HEIGHT * 2.0,
    );
    let _ = write!(
        s,
        r##"<defs>
<clipPath id="sky"><rect x="0" y="0" width="{DESIGN_WIDTH}" height="{HORIZON_Y}"/></clipPath>
<radialGradient id="glow" cx="0.5" cy="0.5" r="0.5">
  <stop offset="0" stop-color="{g}" stop-opacity="{GLOW_CORE_ALPHA}"/>
  <stop offset="{GLOW_MID_STOP}" stop-color="{g}" stop-opacity="{GLOW_MID_ALPHA}"/>
  <stop offset="1" stop-color="{g}" stop-opacity="0"/>
</radialGradient>
<linearGradient id="sun" gradientUnits="userSpaceOnUse" x1="0" y1="{sun_top}" x2="0" y2="{sun_cy}">
  <stop offset="0" stop-color="{sl}"/>
  <stop offset="{SUN_MID_STOP}" stop-color="{su}"/>
  <stop offset="1" stop-color="{sd}"/>
</linearGradient>
<linearGradient id="sea" gradientUnits="userSpaceOnUse" x1="0" y1="{HORIZON_Y}" x2="0" y2="{DESIGN_HEIGHT}">
  <stop offset="0" stop-color="{rf}" stop-opacity="{SEA_ALPHA}"/>
  <stop offset="1" stop-color="{rf}" stop-opacity="0"/>
</linearGradient>
<linearGradient id="halo" gradientUnits="userSpaceOnUse" x1="0" y1="{halo_top}" x2="0" y2="{halo_bottom}">
  <stop offset="0" stop-color="{ll}" stop-opacity="0"/>
  <stop offset="0.5" stop-color="{ll}" stop-opacity="{HALO_ALPHA}"/>
  <stop offset="1" stop-color="{ll}" stop-opacity="0"/>
</linearGradient>
<linearGradient id="line" x1="0" y1="0" x2="1" y2="0">
  <stop offset="0" stop-color="{ln}" stop-opacity="{LINE_EDGE_ALPHA}"/>
  <stop offset="{LINE_SHOULDER}" stop-color="{ln}"/>
  <stop offset="0.5" stop-color="{ll}"/>
  <stop offset="{shoulder_end}" stop-color="{ln}"/>
  <stop offset="1" stop-color="{ln}" stop-opacity="{LINE_EDGE_ALPHA}"/>
</linearGradient>
<linearGradient id="edge" x1="0" y1="0" x2="1" y2="0">
  <stop offset="0" stop-color="#ffffff" stop-opacity="0"/>
  <stop offset="0.16" stop-color="#ffffff" stop-opacity="1"/>
  <stop offset="0.84" stop-color="#ffffff" stop-opacity="1"/>
  <stop offset="1" stop-color="#ffffff" stop-opacity="0"/>
</linearGradient>
<mask id="fade" maskUnits="userSpaceOnUse" x="0" y="0" width="{DESIGN_WIDTH}" height="{DESIGN_HEIGHT}">
  <rect x="0" y="0" width="{DESIGN_WIDTH}" height="{DESIGN_HEIGHT}" fill="url(#edge)"/>
</mask>
</defs>
<g mask="url(#fade)">"##,
        g = glow.hex(),
        sl = sun_light.hex(),
        su = sun.hex(),
        sd = sun_deep.hex(),
        rf = reflection.hex(),
        ll = line_light.hex(),
        ln = line.hex(),
        sun_top = sun_cy - SUN_RADIUS,
        halo_top = HORIZON_Y - HALO_REACH,
        halo_bottom = HORIZON_Y + HALO_REACH,
        shoulder_end = 1.0 - LINE_SHOULDER,
    );
    let _ = write!(
        s,
        r#"<g clip-path="url(#sky)">
<ellipse cx="{cx}" cy="{HORIZON_Y}" rx="{grx}" ry="{GLOW_RADIUS}" fill="url(#glow)"/>
<circle cx="{cx}" cy="{sun_cy}" r="{SUN_RADIUS}" fill="url(#sun)"/>
<path d="M {gx0} {gy0} A {GLINT_RADIUS} {GLINT_RADIUS} 0 0 1 {gx1} {gy1}" fill="none" stroke="{gl}" stroke-opacity="{GLINT_ALPHA}" stroke-width="{GLINT_WIDTH}" stroke-linecap="round"/>
</g>"#,
        grx = GLOW_RADIUS * GLOW_STRETCH,
        gl = glint.hex(),
    );
    let _ = write!(
        s,
        r#"<rect x="0" y="{HORIZON_Y}" width="{DESIGN_WIDTH}" height="{sea_h}" fill="url(#sea)"/>
<rect x="0" y="{halo_top}" width="{DESIGN_WIDTH}" height="{halo_h}" fill="url(#halo)"/>
<rect x="0" y="{line_top}" width="{DESIGN_WIDTH}" height="{LINE_HEIGHT}" rx="{line_r}" fill="url(#line)"/>"#,
        sea_h = DESIGN_HEIGHT - HORIZON_Y,
        halo_top = HORIZON_Y - HALO_REACH,
        halo_h = HALO_REACH * 2.0,
        line_top = HORIZON_Y - LINE_HEIGHT / 2.0,
        line_r = LINE_HEIGHT / 2.0,
    );
    for (i, (y, width, alpha)) in REFLECTION.iter().enumerate() {
        let p = bars[i];
        if p <= 0.0 {
            continue;
        }
        let w = width * (BAR_START_WIDTH + (1.0 - BAR_START_WIDTH) * p);
        let _ = write!(
            s,
            r#"<rect x="{x}" y="{y}" width="{w}" height="{BAR_HEIGHT}" rx="{r}" fill="{c}" fill-opacity="{a}"/>"#,
            x = cx - w / 2.0,
            r = BAR_HEIGHT / 2.0,
            c = reflection.hex(),
            a = alpha * p,
        );
    }
    s.push_str("</g></svg>");
    s
}

/// Rise and bar progress at `ms` into the entrance.
fn progress_at(ms: f32) -> (f32, [f32; 3]) {
    let rise = ease_out_back(ms / RISE_MS).min(1.04);
    let bar = |i: usize| ease_out_cubic((ms - BAR_LEAD_MS - BAR_STAGGER_MS * i as f32) / BAR_MS);
    (rise, [bar(0), bar(1), bar(2)])
}

/// Total entrance length.
fn entrance_ms() -> f32 {
    RISE_MS.max(BAR_LEAD_MS + BAR_STAGGER_MS * 2.0 + BAR_MS)
}

/// Brief repaint window after a live palette change while settled so GPUI finishes async PNG
/// decoding and GPU texture upload without leaving a blank frame.
const PALETTE_REPAINT_WINDOW: Duration = Duration::from_millis(200);

struct SceneCache {
    key: u64,
    frames: Vec<Arc<gpui_kit::Image>>,
}

struct SettledCache {
    key: u64,
    image: Arc<gpui_kit::Image>,
    changed_at: Instant,
}

static CACHE: Mutex<Option<SceneCache>> = Mutex::new(None);
static SETTLED_CACHE: Mutex<Option<SettledCache>> = Mutex::new(None);
/// When Home last appeared, for the entrance; `None` when it is not on screen.
static SHOWN_AT: Mutex<Option<Instant>> = Mutex::new(None);
static REDUCED_MOTION: Mutex<Option<bool>> = Mutex::new(None);

fn palette_key(p: &GestuPalette) -> u64 {
    ((p.primary as u64) << 32)
        ^ (p.secondary as u64)
        ^ ((p.on_background as u64) << 7)
        ^ ((p.dark as u64) << 63)
}

/// Returns the settled (fully risen) Horizon image for `palette`, rasterizing only 1 PNG frame
/// on palette change, plus whether GPUI should keep requesting animation frames while the new
/// texture finishes async decode & upload.
fn settled_frame_for(palette: &GestuPalette) -> (Arc<gpui_kit::Image>, bool) {
    let key = palette_key(palette);
    let mut guard = lock_recover(&SETTLED_CACHE);
    if let Some(c) = guard.as_ref()
        && c.key == key
    {
        return (
            Arc::clone(&c.image),
            c.changed_at.elapsed() < PALETTE_REPAINT_WINDOW,
        );
    }
    let image = Arc::new(gpui_kit::Image::from_bytes(
        gpui_kit::ImageFormat::Png,
        scene_png(palette, 1.0, [1.0; 3]),
    ));
    let changed_at = Instant::now();
    *guard = Some(SettledCache {
        key,
        image: Arc::clone(&image),
        changed_at,
    });
    (image, true)
}

fn frames_for(palette: &GestuPalette) -> Vec<Arc<gpui_kit::Image>> {
    let key = palette_key(palette);
    let mut guard = lock_recover(&CACHE);
    if let Some(c) = guard.as_ref()
        && c.key == key
    {
        return c.frames.clone();
    }
    let existing_settled = {
        let settled_guard = lock_recover(&SETTLED_CACHE);
        settled_guard
            .as_ref()
            .filter(|c| c.key == key)
            .map(|c| Arc::clone(&c.image))
    };
    let total = entrance_ms();
    let frames: Vec<Arc<gpui_kit::Image>> = (0..FRAMES)
        .map(|i| {
            if i == FRAMES - 1 {
                if let Some(img) = existing_settled.as_ref() {
                    return Arc::clone(img);
                }
                return Arc::new(gpui_kit::Image::from_bytes(
                    gpui_kit::ImageFormat::Png,
                    scene_png(palette, 1.0, [1.0; 3]),
                ));
            }
            let ms = total * i as f32 / (FRAMES - 1) as f32;
            let (rise, bars) = progress_at(ms);
            Arc::new(gpui_kit::Image::from_bytes(
                gpui_kit::ImageFormat::Png,
                scene_png(palette, rise, bars),
            ))
        })
        .collect();
    if let Some(last_img) = frames.last() {
        let mut settled_guard = lock_recover(&SETTLED_CACHE);
        if settled_guard.as_ref().is_none_or(|c| c.key != key) {
            *settled_guard = Some(SettledCache {
                key,
                image: Arc::clone(last_img),
                changed_at: Instant::now(),
            });
        }
    }
    *guard = Some(SceneCache {
        key,
        frames: frames.clone(),
    });
    frames
}

/// Marks Home as off screen, so the sun rises again next time it appears.
pub fn home_hidden() {
    *lock_recover(&SHOWN_AT) = None;
}

/// Whether the user asked Windows for fewer animations.
fn reduced_motion() -> bool {
    *lock_recover(&REDUCED_MOTION)
        .get_or_insert_with(|| !gestu_win::client_area_animations_enabled())
}

/// One frame of the scene.
pub struct SceneFrame {
    /// The image to draw now.
    pub image: Arc<gpui_kit::Image>,
    /// True while the entrance runs or a fresh palette texture is uploading: the caller asks for
    /// another frame.
    pub animating: bool,
    /// Frames to keep decoded (empty for fast PNG frames).
    pub preload: Vec<Arc<gpui_kit::Image>>,
}

/// The scene for this frame of the entrance.
pub fn scene_frame(palette: &GestuPalette) -> SceneFrame {
    if reduced_motion() {
        let (image, repainting) = settled_frame_for(palette);
        return SceneFrame {
            image,
            animating: repainting,
            preload: Vec::new(),
        };
    }
    let ms = {
        let mut shown = lock_recover(&SHOWN_AT);
        let started = *shown.get_or_insert_with(Instant::now);
        started.elapsed().as_secs_f32() * 1000.0 + INITIAL_VISIBLE_MS
    };
    let total = entrance_ms();
    if ms >= total {
        // Already settled on Home: build only the single settled frame (~1.5ms) and keep GPUI
        // repainting briefly on a live palette switch until async PNG decode finishes.
        let (image, repainting) = settled_frame_for(palette);
        return SceneFrame {
            image,
            animating: repainting,
            preload: Vec::new(),
        };
    }
    let frames = frames_for(palette);
    let last = frames.len() - 1;
    let idx = (((ms / total) * last as f32).floor() as usize).min(last);
    SceneFrame {
        image: frames[idx].clone(),
        animating: true,
        preload: Vec::new(),
    }
}

/// Design aspect ratio (height / width).
pub fn scene_aspect() -> f32 {
    DESIGN_HEIGHT / DESIGN_WIDTH
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView as _;

    fn palette(dark: bool) -> GestuPalette {
        let mode = if dark {
            gestu_storage::models::ThemeMode::Dark
        } else {
            gestu_storage::models::ThemeMode::Light
        };
        crate::theme::palette_for(
            mode,
            gestu_storage::models::CanvasBackground::default(),
            "",
            "",
            "",
            "",
            dark,
        )
    }

    #[test]
    fn settled_scene_has_every_part() {
        let svg = scene_svg(&palette(true), 1.0, [1.0; 3]);
        assert!(svg.contains("url(#glow)"));
        assert!(svg.contains("url(#sun)"));
        assert!(svg.contains("url(#line)"));
        assert_eq!(
            svg.matches("fill-opacity").count(),
            3,
            "three reflection bars"
        );
    }

    #[test]
    fn settled_png_decodes_and_paints_sun_horizon_and_reflections() {
        for dark in [true, false] {
            let p = palette(dark);
            let bytes = scene_png(&p, 1.0, [1.0; 3]);
            let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                .expect("horizon PNG must decode cleanly");
            assert_eq!(decoded.dimensions(), (SCENE_PX_W, SCENE_PX_H));

            let cx = SCENE_PX_W / 2;
            let horizon_py = ((HORIZON_Y / DESIGN_HEIGHT) * SCENE_PX_H as f32).round() as u32;
            let sun_py = (((HORIZON_Y - 40.0) / DESIGN_HEIGHT) * SCENE_PX_H as f32).round() as u32;
            let bar1_py = ((142.5 / DESIGN_HEIGHT) * SCENE_PX_H as f32).round() as u32;

            let sun_px = decoded.get_pixel(cx, sun_py);
            let line_px = decoded.get_pixel(cx, horizon_py);
            let bar_px = decoded.get_pixel(cx, bar1_py);
            let left_edge_px = decoded.get_pixel(0, horizon_py);
            let right_edge_px = decoded.get_pixel(SCENE_PX_W - 1, horizon_py);

            assert!(
                sun_px[3] > 240,
                "sun disc must be solid above horizon (dark={dark})"
            );
            assert!(
                line_px[3] > 240,
                "horizon line must be solid at center (dark={dark})"
            );
            assert!(
                bar_px[3] > 100,
                "reflection bar must be visible below horizon (dark={dark})"
            );
            assert!(
                left_edge_px[3] < 12,
                "left edge must fade smoothly to transparent"
            );
            assert!(
                right_edge_px[3] < 12,
                "right edge must fade smoothly to transparent"
            );
        }
    }

    #[test]
    fn entrance_settles_at_the_risen_sun() {
        let (rise, bars) = progress_at(entrance_ms());
        assert!((rise - 1.0).abs() < 0.01);
        assert!(bars.iter().all(|b| (*b - 1.0).abs() < 0.01));
        let (rise0, bars0) = progress_at(0.0);
        assert!(rise0.abs() < 0.01);
        assert!(bars0.iter().all(|b| *b <= 0.0));
    }

    #[test]
    fn settled_palette_switch_triggers_repaint_without_rebuilding_all_frames() {
        *CACHE.lock().expect("horizon cache") = None;
        *SETTLED_CACHE.lock().expect("horizon settled cache") = None;
        // Simulate already-settled Home screen.
        *SHOWN_AT.lock().expect("shown") = Some(Instant::now() - Duration::from_secs(5));

        let dark = palette(true);
        let light = palette(false);

        let f1 = scene_frame(&dark);
        assert!(
            f1.animating,
            "first settled frame must keep repainting briefly so GPUI uploads the PNG"
        );
        assert!(
            CACHE.lock().expect("horizon cache").is_none(),
            "settled render should build only 1 PNG, not the full entrance frame list"
        );

        // Expire repaint window, then verify settled frame stops animating.
        if let Some(c) = SETTLED_CACHE
            .lock()
            .expect("horizon settled cache")
            .as_mut()
        {
            c.changed_at = Instant::now() - Duration::from_secs(1);
        }
        let f1_idle = scene_frame(&dark);
        assert!(
            !f1_idle.animating,
            "once repaint window expires, frame should idle"
        );

        // Live palette switch while settled must trigger repaint window again.
        let f2 = scene_frame(&light);
        assert!(
            f2.animating,
            "live palette change while settled must schedule repaint window"
        );
        assert!(
            CACHE.lock().expect("horizon cache").is_none(),
            "live palette switch while settled must not rasterize all entrance frames"
        );

        home_hidden();
        assert!(SHOWN_AT.lock().expect("shown").is_none());
    }
}
