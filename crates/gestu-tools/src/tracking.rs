//! Local vision between perception and input. No inference or input synthesis here.
//! A match is a translation within a freshly captured copy of the same surface.
use image::RgbImage;
use std::sync::Arc;

#[inline]
fn distance(a: [u8; 3], b: [u8; 3]) -> u32 {
    (a[0].abs_diff(b[0]) as u32 + a[1].abs_diff(b[1]) as u32 + a[2].abs_diff(b[2]) as u32) / 3
}

/// Ignore compression noise. A small changed label or an edge still counts.
pub fn changed(a: &[u8], b: &[u8], stride: usize) -> bool {
    if a.len() != b.len() || stride < 3 {
        return true;
    }
    let threshold = (a.len() / stride / 40).max(2);
    a.chunks_exact(stride)
        .zip(b.chunks_exact(stride))
        .filter(|(p, q)| (0..3).any(|i| p[i].abs_diff(q[i]) > 22))
        .take(threshold)
        .count()
        >= threshold
}

/// Compare a spatial grid of small tiles so local changes are not diluted by a large page.
pub fn delta(a: &RgbImage, b: &RgbImage) -> Option<[u32; 4]> {
    let (w, h) = a.dimensions();
    if a.dimensions() != b.dimensions() {
        return Some([0, 0, b.width(), b.height()]);
    }
    let a_raw = a.as_raw();
    let b_raw = b.as_raw();
    let row_stride = w as usize * 3;
    let (mut l, mut t, mut r, mut d) = (w, h, 0, 0);
    for y in (0..h).step_by(2) {
        let row_off = y as usize * row_stride;
        for x in (0..w).step_by(2) {
            let i = row_off + x as usize * 3;
            let pa = [a_raw[i], a_raw[i + 1], a_raw[i + 2]];
            let pb = [b_raw[i], b_raw[i + 1], b_raw[i + 2]];
            if distance(pa, pb) > 22 {
                l = l.min(x);
                t = t.min(y);
                r = r.max(x + 1);
                d = d.max(y + 1);
            }
        }
    }
    (r > l && d > t).then(|| [l, t, r - l, d - t])
}

/// Compact RGB thumbnail for fast raw-pixel change detection before JPEG encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub src_width: u32,
    pub src_height: u32,
    rgb: Vec<u8>,
}

impl Thumbnail {
    const MAX_DIM: u32 = 240;

    fn dims(src_width: u32, src_height: u32) -> Option<(u32, u32)> {
        if src_width == 0 || src_height == 0 {
            return None;
        }
        let max_side = src_width.max(src_height);
        if max_side <= Self::MAX_DIM {
            Some((src_width, src_height))
        } else {
            let scale = Self::MAX_DIM as f64 / max_side as f64;
            let tw = ((src_width as f64 * scale).round() as u32).clamp(1, Self::MAX_DIM);
            let th = ((src_height as f64 * scale).round() as u32).clamp(1, Self::MAX_DIM);
            Some((tw, th))
        }
    }

    pub fn from_bgra(bgra: &[u8], src_width: u32, src_height: u32) -> Option<Self> {
        let expected = (src_width as usize)
            .checked_mul(src_height as usize)?
            .checked_mul(4)?;
        if bgra.len() < expected {
            return None;
        }
        let (tw, th) = Self::dims(src_width, src_height)?;
        let x_offs: Vec<usize> = (0..tw)
            .map(|x| ((u64::from(x) * u64::from(src_width)) / u64::from(tw)) as usize * 4)
            .collect();
        let row_bytes = src_width as usize * 4;
        let mut rgb = Vec::with_capacity(tw as usize * th as usize * 3);
        for y in 0..th {
            let sy = ((u64::from(y) * u64::from(src_height)) / u64::from(th)) as usize;
            let row = &bgra[sy * row_bytes..(sy + 1) * row_bytes];
            for &xo in &x_offs {
                rgb.push(row[xo + 2]);
                rgb.push(row[xo + 1]);
                rgb.push(row[xo]);
            }
        }
        Some(Self {
            width: tw,
            height: th,
            src_width,
            src_height,
            rgb,
        })
    }

    pub fn from_rgb(img: &RgbImage) -> Option<Self> {
        let (src_width, src_height) = img.dimensions();
        let (tw, th) = Self::dims(src_width, src_height)?;
        let raw = img.as_raw();
        let x_offs: Vec<usize> = (0..tw)
            .map(|x| ((u64::from(x) * u64::from(src_width)) / u64::from(tw)) as usize * 3)
            .collect();
        let row_bytes = src_width as usize * 3;
        let mut rgb = Vec::with_capacity(tw as usize * th as usize * 3);
        for y in 0..th {
            let sy = ((u64::from(y) * u64::from(src_height)) / u64::from(th)) as usize;
            let row = &raw[sy * row_bytes..(sy + 1) * row_bytes];
            for &xo in &x_offs {
                rgb.push(row[xo]);
                rgb.push(row[xo + 1]);
                rgb.push(row[xo + 2]);
            }
        }
        Some(Self {
            width: tw,
            height: th,
            src_width,
            src_height,
            rgb,
        })
    }

    /// Compare two thumbnails, ignoring isolated single-pixel jitter/caret flicker,
    /// and returning the changed bounding box mapped back into `other`'s source pixel space.
    pub fn delta(&self, other: &Thumbnail) -> Option<[u32; 4]> {
        if (self.width, self.height) != (other.width, other.height)
            || (self.src_width, self.src_height) != (other.src_width, other.src_height)
        {
            return Some([0, 0, other.src_width, other.src_height]);
        }
        let total = (self.width as usize) * (self.height as usize);
        let min_changed = (total / 10_000).clamp(2, 4);
        let (mut l, mut t, mut r, mut d) = (self.width, self.height, 0u32, 0u32);
        let mut count = 0usize;
        for y in 0..self.height {
            let row_off = y as usize * self.width as usize * 3;
            for x in 0..self.width {
                let i = row_off + x as usize * 3;
                let pa = [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]];
                let pb = [other.rgb[i], other.rgb[i + 1], other.rgb[i + 2]];
                if distance(pa, pb) > 22 {
                    count += 1;
                    l = l.min(x);
                    t = t.min(y);
                    r = r.max(x + 1);
                    d = d.max(y + 1);
                }
            }
        }
        if count < min_changed || r <= l || d <= t {
            return None;
        }
        let sx = other.src_width as f64 / self.width as f64;
        let sy = other.src_height as f64 / self.height as f64;
        let sl = ((l as f64 * sx).floor() as u32).min(other.src_width.saturating_sub(1));
        let st = ((t as f64 * sy).floor() as u32).min(other.src_height.saturating_sub(1));
        let sr = ((r as f64 * sx).ceil() as u32).clamp(sl + 1, other.src_width);
        let sd = ((d as f64 * sy).ceil() as u32).clamp(st + 1, other.src_height);
        Some([sl, st, sr - sl, sd - st])
    }
}

pub struct Lock {
    // All offsets and results are in the coordinate system of the reference bitmap.
    probes: Vec<(i32, i32, [u8; 3])>,
    dims: (u32, u32),
    scale: f64,
    center: (i32, i32),
}
impl Lock {
    pub fn acquire(rgb: Arc<RgbImage>, x: f64, y: f64) -> Result<Self, String> {
        let (w, h) = rgb.dimensions();
        if !x.is_finite()
            || !y.is_finite()
            || !(0.0..w as f64).contains(&x)
            || !(0.0..h as f64).contains(&y)
        {
            return Err("Outside tracking image".into());
        }
        let center = (x as i32, y as i32);
        let scale = (w.max(h) as f64 / 1100.).clamp(0.6, 3.);
        let mut probes = Vec::new();
        let mut min = 255;
        let mut max = 0;
        // Sample both the interior and the boundaries. Match color and texture,
        // independent of the direction of travel or a page's DOM structure.
        for r in [0., 5., 10., 16., 23., 31., 40., 50., 62., 76., 94.] {
            let count = if r == 0. { 1 } else { 16 };
            for i in 0..count {
                let angle = std::f64::consts::TAU * i as f64 / count as f64;
                let dx = (r * scale * angle.cos()).round() as i32;
                let dy = (r * scale * angle.sin()).round() as i32;
                let (px, py) = ((center.0 + dx) as u32, (center.1 + dy) as u32);
                if px >= w || py >= h {
                    continue;
                }
                let v = rgb.get_pixel(px, py).0;
                let avg = v.iter().map(|&v| u32::from(v)).sum::<u32>() / 3;
                min = min.min(avg);
                max = max.max(avg);
                probes.push((dx, dy, v));
            }
        }
        let contrast = probes
            .iter()
            .filter(|p| distance(p.2, probes[0].2) > 32)
            .count();
        if probes.len() < 40 || (max - min < 25 && contrast < 6) || contrast < 4 {
            return Err("No distinctive region here. Use a label or select a visible edge.".into());
        }
        Ok(Self {
            probes,
            dims: (w, h),
            scale,
            center,
        })
    }
    pub fn locate(&self, fresh: &RgbImage) -> Result<(u32, u32), String> {
        if fresh.dimensions() != self.dims {
            return Err("Tracking image resized".into());
        }
        let (w, h) = self.dims;
        let score = |x: i32, y: i32, cut: u32| {
            let mut cost = 0;
            for &(dx, dy, c) in &self.probes {
                let (px, py) = ((x + dx) as u32, (y + dy) as u32);
                cost += if px < w && py < h {
                    distance(c, fresh.get_pixel(px, py).0)
                        .saturating_sub(6)
                        .min(72)
                } else {
                    32
                };
                if cost > cut {
                    return cost;
                }
            }
            cost
        };
        let limit = 13 * self.probes.len() as u32;
        let step = (4. * self.scale).round().clamp(3., 10.) as usize;
        let mut candidates = Vec::new();
        let mut consider = |x, y| {
            let err = score(x, y, limit);
            if err <= limit {
                candidates.push((err, x, y));
            }
        };
        consider(self.center.0, self.center.1);
        for y in (0..h as i32).step_by(step) {
            for x in (0..w as i32).step_by(step) {
                consider(x, y);
            }
        }
        candidates.sort_unstable();
        let &(err, x, y) = candidates.first().ok_or("Moving target lost. Reobserve.")?;
        let radius = (23. * self.scale).round() as i32;
        let mut best = (err, x, y);
        let mut other = u32::MAX;
        let mut seeds: Vec<(i32, i32)> = Vec::new();
        for &(_, sx, sy) in &candidates {
            if seeds
                .iter()
                .any(|(x, y)| (x - sx).abs().max((y - sy).abs()) <= radius)
            {
                continue;
            }
            if seeds.len() >= 8 {
                break;
            }
            seeds.push((sx, sy));
            let d = step as i32;
            let mut opt = (u32::MAX, sx, sy);
            for py in (sy - d).max(0)..=(sy + d).min(h as i32 - 1) {
                for px in (sx - d).max(0)..=(sx + d).min(w as i32 - 1) {
                    let e = score(px, py, opt.0.min(limit));
                    if e < opt.0 && e <= limit {
                        opt = (e, px, py)
                    }
                }
            }
            if seeds.len() == 1 {
                best = opt
            } else if opt.0 < best.0 {
                other = best.0;
                best = opt
            } else {
                other = other.min(opt.0)
            }
        }
        if best.0 > limit || other <= best.0 + 2 * self.probes.len() as u32 {
            return Err("Moving target ambiguous. Reobserve before clicking.".into());
        }
        Ok((best.1 as u32, best.2 as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    fn scene(points: &[(u32, u32)]) -> RgbImage {
        RgbImage::from_fn(740, 390, |x, y| {
            if points
                .iter()
                .any(|&(a, b)| x.abs_diff(a) < 42 && y.abs_diff(b) < 22)
            {
                Rgb([120, 25, 91])
            } else {
                Rgb([222, 223, 230])
            }
        })
    }
    #[test]
    fn tracks_translation_in_both_axes_and_rejects_ambiguity() {
        let a = scene(&[(130, 208)]);
        let l = Lock::acquire(Arc::new(a.clone()), 130., 208.).unwrap();
        let b = scene(&[(510, 135)]);
        let (x, y) = l.locate(&b).unwrap();
        assert!(x.abs_diff(510) < 6 && y.abs_diff(135) < 6);
        assert!(l.locate(&scene(&[(510, 135), (130, 208)])).is_err());
        assert!(l.locate(&scene(&[])).is_err());
        assert!(Lock::acquire(Arc::new(scene(&[])), 300., 200.).is_err());
        assert!(delta(&a, &a).is_none());
        assert!(delta(&a, &b).is_some());
    }
    #[test]
    fn ignores_small_render_noise() {
        let a = vec![12; 1600];
        let mut b = a.clone();
        b[1] = 255;
        assert!(!changed(&a, &b, 4));
        b[..200].fill(104);
        assert!(changed(&a, &b, 4));
        assert!(changed(&a, &b[18..], 4));
    }
    #[test]
    fn thumbnail_matches_bgra_and_rgb_and_filters_caret_flicker() {
        let (w, h) = (1280u32, 800u32);
        let rgb = RgbImage::from_fn(w, h, |x, y| {
            Rgb([(x % 251) as u8, (y % 239) as u8, ((x + y) % 199) as u8])
        });
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for px in rgb.pixels() {
            bgra.push(px[2]);
            bgra.push(px[1]);
            bgra.push(px[0]);
            bgra.push(255);
        }
        let t_rgb = Thumbnail::from_rgb(&rgb).unwrap();
        let t_bgra = Thumbnail::from_bgra(&bgra, w, h).unwrap();
        assert_eq!(t_rgb, t_bgra);
        assert!(t_rgb.delta(&t_bgra).is_none());

        // Single-pixel flicker / tiny 1px caret stays below threshold.
        let mut caret = bgra.clone();
        for dy in 0..10 {
            let off = ((100 + dy) * w as usize + 100) * 4;
            caret[off] = 255;
            caret[off + 1] = 255;
            caret[off + 2] = 255;
        }
        let t_caret = Thumbnail::from_bgra(&caret, w, h).unwrap();
        assert!(t_bgra.delta(&t_caret).is_none());

        // A real button/label update (60x24 box) triggers delta with mapped source bounds.
        let mut updated = bgra.clone();
        for y in 200..224 {
            for x in 400..460 {
                let off = (y * w as usize + x) * 4;
                updated[off] = 10;
                updated[off + 1] = 240;
                updated[off + 2] = 250;
            }
        }
        let t_updated = Thumbnail::from_bgra(&updated, w, h).unwrap();
        let region = t_bgra.delta(&t_updated).expect("real UI change detected");
        assert!(region[0] <= 410 && region[0] + region[2] >= 450);
        assert!(region[1] <= 206 && region[1] + region[3] >= 218);

        // Resized surface always reports a change covering the new dimensions.
        let smaller = vec![80u8; 640 * 480 * 4];
        let t_small = Thumbnail::from_bgra(&smaller, 640, 480).unwrap();
        assert_eq!(t_bgra.delta(&t_small), Some([0, 0, 640, 480]));
    }
}
