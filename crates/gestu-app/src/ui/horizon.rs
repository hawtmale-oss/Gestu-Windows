//! Home, in the Horizon design (ported from Android's `HorizonScene` / `HorizonHome`).
//!
//! The scene is one artwork — glow, rising sun, glint, horizon line, halo, sea and three
//! reflection bars — drawn in its own 390 × 184 design space and scaled to the width it is given.
//! UI flows below it, never between its parts. It is generated as SVG from the realm's colours
//! and rasterised by the image pipeline, so the radial glow and gradients match the phone.


use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::theme::GestuPalette;

const DESIGN_WIDTH: f32 = 390.0;
const DESIGN_HEIGHT: f32 = 184.0;
const HORIZON_Y: f32 = 124.0;
const LINE_HEIGHT: f32 = 6.0;

const GLOW_RADIUS: f32 = 124.0;
const GLOW_STRETCH: f32 = 1.6;
const GLOW_CORE_ALPHA: f32 = 0.38;
const GLOW_MID_STOP: f32 = 0.5;
const GLOW_MID_ALPHA: f32 = 0.08;

const SUN_RADIUS: f32 = 84.0;
const SUN_MID_STOP: f32 = 0.72;
const SUN_LIGHT_MIX: f32 = 0.45;
const SUN_DEEP_MIX: f32 = 0.12;

const GLINT_RADIUS: f32 = 80.0;
const GLINT_WIDTH: f32 = 3.0;
const GLINT_ALPHA: f32 = 0.55;
const GLINT_MIX: f32 = 0.82;
const GLINT_START_DEGREES: f32 = 208.5;
const GLINT_SWEEP_DEGREES: f32 = 45.8;

const LINE_LIGHT_MIX: f32 = 0.55;
const LINE_FROST_MIX: f32 = 0.35;
const LINE_EDGE_ALPHA: f32 = 0.15;
const LINE_SHOULDER: f32 = 0.18;
const HALO_REACH: f32 = 14.0;
const HALO_ALPHA: f32 = 0.22;
const SEA_ALPHA: f32 = 0.09;

const BAR_HEIGHT: f32 = 7.0;
const BAR_START_WIDTH: f32 = 0.6;

/// `(x, y, width, alpha)` of the three reflection bars, top to bottom.
const REFLECTION: [(f32, f32, f32); 3] = [(139.0, 200.0, 0.55), (155.0, 140.0, 0.36), (171.0, 90.0, 0.20)];

/// The widest the scene grows, so a wide window keeps a sun rather than a dome.
pub const SCENE_MAX_WIDTH: f32 = 520.0;

/// The rise lasts this long; the bars follow on a stagger.
const RISE_MS: f32 = 900.0;
const BAR_LEAD_MS: f32 = 180.0;
const BAR_STAGGER_MS: f32 = 60.0;
const BAR_MS: f32 = 650.0;
/// Animation frames rendered for the rise (the last one is the settled scene).
const FRAMES: usize = 28;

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
        Rgb(
            self.0 + (other.0 - self.0) * t,
            self.1 + (other.1 - self.1) * t,
            self.2 + (other.2 - self.2) * t,
        )
    }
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

/// The scene as SVG at the given rise (0 = sun below the line, 1 = risen) and bar progress.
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
    // Sky: glow, sun and glint, cut off at the horizon.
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
    // Sea, halo and the horizon line.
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
    // Reflection bars, widening and brightening as they arrive.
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
    // The edge fade lets a desktop-wide window keep the scene without hard sides; on a phone the
    // scene spans the screen, so Android has no edge to hide.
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

struct SceneCache {
    key: u64,
    frames: Vec<Arc<gpui_kit::Image>>,
}

static CACHE: Mutex<Option<SceneCache>> = Mutex::new(None);
/// When Home last appeared, for the entrance; `None` when it is not on screen.
static SHOWN_AT: Mutex<Option<Instant>> = Mutex::new(None);
static REDUCED_MOTION: Mutex<Option<bool>> = Mutex::new(None);

fn palette_key(p: &GestuPalette) -> u64 {
    ((p.primary as u64) << 32) ^ (p.secondary as u64) ^ ((p.on_background as u64) << 7)
}

fn frames_for(palette: &GestuPalette) -> Vec<Arc<gpui_kit::Image>> {
    let key = palette_key(palette);
    let mut guard = CACHE.lock().expect("horizon cache");
    if let Some(c) = guard.as_ref()
        && c.key == key
    {
        return c.frames.clone();
    }
    let total = entrance_ms();
    let frames: Vec<Arc<gpui_kit::Image>> = (0..FRAMES)
        .map(|i| {
            let ms = total * i as f32 / (FRAMES - 1) as f32;
            let (rise, bars) = if i == FRAMES - 1 { (1.0, [1.0; 3]) } else { progress_at(ms) };
            Arc::new(gpui_kit::Image::from_bytes(
                gpui_kit::ImageFormat::Svg,
                scene_svg(palette, rise, bars).into_bytes(),
            ))
        })
        .collect();
    *guard = Some(SceneCache {
        key,
        frames: frames.clone(),
    });
    frames
}

/// Marks Home as off screen, so the sun rises again next time it appears.
pub fn home_hidden() {
    *SHOWN_AT.lock().expect("shown") = None;
}

/// Whether the user asked Windows for fewer animations.
fn reduced_motion() -> bool {
    *REDUCED_MOTION
        .lock()
        .expect("rm")
        .get_or_insert_with(|| !gestu_win::client_area_animations_enabled())
}

/// Time given to decode every frame before the rise starts; frame 0 holds meanwhile.
const PRELOAD_MS: f32 = 260.0;

/// One frame of the scene.
pub struct SceneFrame {
    /// The image to draw now.
    pub image: Arc<gpui_kit::Image>,
    /// True while the entrance runs: the caller asks for another frame.
    pub animating: bool,
    /// Frames to keep decoded (drawn invisibly) so each is ready when its turn comes.
    pub preload: Vec<Arc<gpui_kit::Image>>,
}

/// The scene for this frame of the entrance.
pub fn scene_frame(palette: &GestuPalette) -> SceneFrame {
    let frames = frames_for(palette);
    let last = frames.len() - 1;
    let settled = |frames: &[Arc<gpui_kit::Image>]| SceneFrame {
        image: frames[last].clone(),
        animating: false,
        preload: Vec::new(),
    };
    if reduced_motion() {
        return settled(&frames);
    }
    let mut shown = SHOWN_AT.lock().expect("shown");
    let started = *shown.get_or_insert_with(Instant::now);
    let ms = started.elapsed().as_secs_f32() * 1000.0 - PRELOAD_MS;
    let total = entrance_ms();
    if ms >= total {
        return settled(&frames);
    }
    let idx = if ms <= 0.0 {
        0
    } else {
        (((ms / total) * last as f32).floor() as usize).min(last)
    };
    SceneFrame {
        image: frames[idx].clone(),
        animating: true,
        preload: frames,
    }
}

/// Design aspect ratio (height / width).
pub fn scene_aspect() -> f32 {
    DESIGN_HEIGHT / DESIGN_WIDTH
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> GestuPalette {
        crate::theme::palette_for(
            gestu_storage::models::ThemeMode::ALL[0],
            gestu_storage::models::CanvasBackground::default(),
            "",
            "",
            "",
            "",
            true,
        )
    }

    #[test]
    fn settled_scene_has_every_part() {
        let svg = scene_svg(&palette(), 1.0, [1.0; 3]);
        assert!(svg.contains("url(#glow)"));
        assert!(svg.contains("url(#sun)"));
        assert!(svg.contains("url(#line)"));
        assert_eq!(svg.matches("fill-opacity").count(), 3, "three reflection bars");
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
}
