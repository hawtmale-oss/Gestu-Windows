//! Shared desktop and browser observation contract. Coordinates always belong to one frame.
use crate::registry::ToolContext;
use gestu_llm::control::{self, TURN};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Request {
    owner: String,
    frame: Option<String>,
    intent: Option<String>,
    tab: Option<String>,
    track: bool,
    live: bool,
    generation: u64,
    approval_target: std::sync::OnceLock<(String, String)>,
}
tokio::task_local! {static REQUEST: Request;}
pub async fn scope<F: std::future::Future<Output = Value>>(
    ctx: &ToolContext,
    args: &Value,
    job: F,
) -> Value {
    let turn = TURN.try_with(|s| s.id.clone()).ok();
    for key in ["intent_id", "frame_id"] {
        if let Some(v) = args.get(key)
            && !v
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 128)
        {
            return json!({"success":false,"error":format!("Invalid {key}")});
        }
    }
    let req = Request {
        owner: turn.clone().unwrap_or_else(|| {
            format!(
                "{}:{:?}:{:?}",
                ctx.data_dir.display(),
                ctx.conversation_id,
                ctx.browser_profile
            )
        }),
        frame: args["frame_id"].as_str().map(str::to_owned),
        intent: args["intent_id"].as_str().map(str::to_owned),
        tab: args["tab_id"].as_str().map(str::to_owned),
        track: args["track"] == true,
        live: turn.is_some()
            && !ctx.unattended
            && ctx.subagent_mode.is_none()
            && ctx.settings.live_observation(),
        generation: control::generation(),
        approval_target: Default::default(),
    };
    let _guard = if turn.is_none() {
        Some(control::CONTROL_LOCK.lock().await)
    } else {
        None
    };
    REQUEST
        .scope(req, async {
            if let Err(e) = check() {
                return json!({"success":false,"error":e});
            }
            job.await
        })
        .await
}
/// Bind an approval request to its exact tab and document until the mutation starts.
pub fn bind_target(surface: &str, stamp: &str) -> Result<(), String> {
    check()?;
    REQUEST
        .try_with(|r| {
            let (expected, target) = r
                .approval_target
                .get_or_init(|| (surface.into(), stamp.into()));
            if expected != surface || target != stamp {
                return Err("The browser target changed during approval. Observe again.".into());
            }
            Ok(())
        })
        .unwrap_or(Ok(()))
}

pub fn check() -> Result<(), String> {
    if !control::active()
        || REQUEST
            .try_with(|r| r.generation != control::generation())
            .unwrap_or(false)
    {
        return Err("Control interrupted. Observe again before resuming.".into());
    }
    Ok(())
}
pub fn owner() -> String {
    REQUEST.try_with(|r| r.owner.clone()).unwrap_or_default()
}
pub fn explicit() -> Option<String> {
    REQUEST.try_with(|r| r.frame.clone()).ok().flatten()
}
pub fn tab() -> Option<String> {
    REQUEST.try_with(|r| r.tab.clone()).ok().flatten()
}
pub fn watch() -> Option<control::Lease> {
    REQUEST
        .try_with(|r| r.live)
        .unwrap_or(false)
        .then(|| TURN.try_with(|s| s.lease()).ok())
        .flatten()
}
pub fn put_image(dir: &Path, prefix: &str, bytes: Vec<u8>) -> Result<String, String> {
    if let Ok(session) = TURN.try_with(Clone::clone) {
        return Ok(session.image(bytes));
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("{prefix}_{}.jpg", Uuid::new_v4()));
    std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
    Ok(file.display().to_string())
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub id: String,
    owner: String,
    pub surface: String,
    pub stamp: String,
    pub source: [f64; 4],
    pub image: [u32; 2],
    pub(crate) window: Option<(
        crate::desktop_control::target::Window,
        crate::desktop_control::target::Bounds,
    )>,
    pub original: [f64; 4],
    origin: String,
    captured: Instant,
    epoch: u64,
}
static FRAMES: Mutex<VecDeque<Frame>> = Mutex::new(VecDeque::new());
impl Frame {
    pub fn new(surface: String, stamp: String, source: [f64; 4], image: [u32; 2]) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            owner: owner(),
            surface,
            stamp,
            source,
            image,
            window: None,
            original: source,
            origin: Uuid::new_v4().to_string(),
            captured: Instant::now(),
            epoch: control::generation(),
        }
    }
    pub fn scale(&self) -> (f64, f64) {
        (
            self.source[2] / self.image[0] as f64,
            self.source[3] / self.image[1] as f64,
        )
    }
    pub fn map(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        if !(0.0..self.image[0] as f64).contains(&x) || !(0.0..self.image[1] as f64).contains(&y) {
            return Err(
                "Point outside image. Use its actual pixel dimensions or take a fresh screenshot."
                    .into(),
            );
        }
        let (sx, sy) = self.scale();
        Ok((self.source[0] + x * sx, self.source[1] + y * sy))
    }
    pub fn publish(self, v: &mut Value) {
        let (sx, sy) = self.scale();
        v["frame_id"] = json!(self.id);
        v["scale_x"] = json!(sx);
        v["scale_y"] = json!(sy);
        v["origin_x"] = json!(self.source[0]);
        v["origin_y"] = json!(self.source[1]);
        let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        frames.retain(|f| {
            f.captured.elapsed() < Duration::from_secs(60)
                && (f.owner != self.owner || f.surface != self.surface || f.origin == self.origin)
        });
        if frames.len() >= 64 {
            frames.pop_front();
        }
        frames.push_back(self);
    }
    pub fn validate(&self, surface: &str, stamp: &str) -> Result<(), String> {
        check()?;
        if self.surface != surface
            || self.stamp != stamp
            || self.epoch != control::generation()
            || self.captured.elapsed() > Duration::from_secs(60)
            || explicit().is_some_and(|id| self.id != id)
        {
            return Err(
                "Stale frame or changed target. Request a fresh view before acting.".into(),
            );
        }
        Ok(())
    }
    /// Lookup for observation only. Actions use latest().
    pub fn for_crop(surface: &str, stamp: &str) -> Result<Self, String> {
        Self::lookup(surface, stamp, true)
    }
    pub fn latest(surface: &str, stamp: &str) -> Result<Self, String> {
        Self::lookup(surface, stamp, false)
    }
    pub fn pixels(&self) -> Option<std::sync::Arc<image::RgbImage>> {
        TURN.try_with(|s| s.pixels(&self.origin)).ok().flatten()
    }
    pub fn record(&self, rgb: image::RgbImage, out: &mut Value) {
        let _ = TURN.try_with(|session| {
            let prev = FRAMES.lock().ok().and_then(|entries| {
                entries
                    .iter()
                    .rev()
                    .find(|f| {
                        f.owner == self.owner
                            && f.surface == self.surface
                            && f.stamp == self.stamp
                            && f.original == self.original
                            && f.epoch == self.epoch
                            && f.captured.elapsed() < Duration::from_secs(60)
                    })
                    .cloned()
            });
            if let Some(old) = prev.and_then(|f| f.pixels()) {
                let change = crate::tracking::delta(&old, &rgb);
                out["visual_change"] = json!(change.is_some());
                if let Some([x, y, w, h]) = change {
                    let sx = self.original[2] / rgb.width() as f64;
                    let sy = self.original[3] / rgb.height() as f64;
                    out["changed_region"] = json!([
                        self.original[0] + x as f64 * sx,
                        self.original[1] + y as f64 * sy,
                        w as f64 * sx,
                        h as f64 * sy
                    ]);
                }
            }
            session.keep_pixels(&self.origin, rgb);
        });
    }
    pub fn inherit(&mut self, parent: &Frame) {
        self.origin = parent.origin.clone();
        self.original = parent.original;
        self.captured = parent.captured;
    }
    pub fn extract(&self, area: [f64; 4]) -> Option<image::RgbImage> {
        let src = self.pixels()?;
        let [a, b, w, h] = self.original;
        let [x, y, c, d] = area;
        let sx = src.width() as f64 / w;
        let sy = src.height() as f64 / h;
        if x < a - 0.01 || y < b - 0.01 || x + c > a + w + 0.01 || y + d > b + h + 0.01 {
            return None;
        }
        let l = (((x - a) * sx).round() as u32).min(src.width() - 1);
        let t = (((y - b) * sy).round() as u32).min(src.height() - 1);
        let width = ((c * sx).round() as u32).clamp(1, src.width() - l);
        let height = ((d * sy).round() as u32).clamp(1, src.height() - t);
        Some(image::imageops::crop_imm(&*src, l, t, width, height).to_image())
    }
    pub fn tracker(&self, x: f64, y: f64) -> Result<VisualTarget, String> {
        let rgb = self.pixels().ok_or("Tracking needs a fresh screenshot")?;
        let [a, b, w, h] = self.original;
        let (iw, ih) = rgb.dimensions();
        let lock =
            crate::tracking::Lock::acquire(rgb, (x - a) * iw as f64 / w, (y - b) * ih as f64 / h)?;
        Ok(VisualTarget {
            lock,
            area: self.original,
            size: (iw, ih),
        })
    }
    fn lookup(surface: &str, stamp: &str, reading: bool) -> Result<Self, String> {
        let owner = owner();
        let req_id = explicit();
        let mut frame = {
            let frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
            let newest = frames
                .iter()
                .rev()
                .find(|f| f.owner == owner && f.surface == surface)
                .ok_or("No current frame for this target. Capture it first.")?;
            if let Some(id) = req_id.as_deref() {
                frames
                    .iter()
                    .rev()
                    .find(|f| {
                        f.owner == owner
                            && f.surface == surface
                            && f.id == id
                            && (reading || f.origin == newest.origin)
                    })
                    .cloned()
                    .ok_or("Stale frame or changed target. Request a fresh view before acting.")?
            } else {
                newest.clone()
            }
        };
        if let Some((win, old)) = &mut frame.window {
            let now = win.bounds()?;
            if old.rect[2..] != now.rect[2..] || old.dpi != now.dpi {
                return Err("Window resized or DPI changed. Capture it again.".into());
            }
            frame.source[0] += f64::from(now.rect[0] - old.rect[0]);
            frame.source[1] += f64::from(now.rect[1] - old.rect[1]);
            frame.original[0] += f64::from(now.rect[0] - old.rect[0]);
            frame.original[1] += f64::from(now.rect[1] - old.rect[1]);
            *old = now;
            frame.validate(surface, &frame.stamp)?;
        } else {
            frame.validate(surface, stamp)?;
        }
        Ok(frame)
    }
}
pub struct VisualTarget {
    lock: crate::tracking::Lock,
    pub area: [f64; 4],
    pub size: (u32, u32),
}
impl VisualTarget {
    pub fn locate(&self, fresh: &image::RgbImage) -> Result<(f64, f64), String> {
        check()?;
        let (x, y) = self.lock.locate(fresh)?;
        let [a, b, w, h] = self.area;
        Ok((
            a + x as f64 * w / self.size.0 as f64,
            b + y as f64 * h / self.size.1 as f64,
        ))
    }
}
pub fn tracking() -> bool {
    REQUEST.try_with(|r| r.track).unwrap_or(false)
}
pub fn reset_pixels() {
    let _ = TURN.try_with(|s| s.clear_pixels());
}
/// At-most-once delivery per observed state. Reject duplicates even if the app times out
/// after dispatch. A deliberate repeat requires fresh evidence or a distinct explicit intent.
static SENT: LazyLock<Mutex<VecDeque<(Instant, String)>>> = LazyLock::new(Default::default);
pub fn claim(surface: &str, frame: Option<&Frame>, action: &str) -> Result<(), String> {
    check()?;
    let id = REQUEST.try_with(|r| r.intent.clone()).ok().flatten();
    let key = if let Some(id) = id {
        format!("{}:{surface}:intent:{id}", owner())
    } else if let Some(f) = frame {
        format!("{}:{surface}:{}:{action}", owner(), f.id)
    } else {
        return Ok(());
    };
    let mut ledger = SENT.lock().unwrap_or_else(|e| e.into_inner());
    ledger.retain(|(t, _)| t.elapsed() < Duration::from_secs(120));
    if ledger.iter().any(|(_, k)| k == &key) {
        return Err(
            "This input was already dispatched. Verify the result before repeating.".into(),
        );
    }
    if ledger.len() >= 512 {
        ledger.pop_front();
    }
    ledger.push_back((Instant::now(), key));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_and_reject_invalid_points() {
        for w in [720, 896, 1280, 1920, 2560] {
            for origin in [-1920., 0., 960.] {
                for scale in [1., 1.25, 1.5, 2.] {
                    let frame = Frame::new(
                        "test".into(),
                        "doc".into(),
                        [origin, 47., 1920. * scale, 1080. * scale],
                        [w, 540],
                    );
                    assert_eq!(
                        frame.map(w as f64 / 2., 270.).unwrap(),
                        (origin + 960. * scale, 47. + 540. * scale)
                    );
                    for p in [-1., w as f64, f64::NAN] {
                        assert!(frame.map(p, 2.).is_err());
                    }
                }
            }
        }
        let f = Frame::new(
            "test".into(),
            "doc".into(),
            [400., 250., 200., 100.],
            [600, 300],
        );
        assert_eq!(f.map(150., 60.).unwrap(), (450., 270.));
        assert!(f.validate("test", "new document").is_err());
        assert!(f.validate("other", "doc").is_err());
        claim("test", Some(&f), "click").unwrap();
        assert!(claim("test", Some(&f), "click").is_err());
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    #[tokio::test]
    async fn sibling_crops_preserve_explicit_frame_ids_until_fresh_capture() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(std::sync::Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir().join(Uuid::new_v4().to_string()),
        );
        let s = control::Session::new(None, None);
        TURN.scope(s.clone(), async {
            let mut out = json!({});
            scope(&ctx, &json!({}), async {
                let f = Frame::new(
                    "crop-test".into(),
                    "visible".into(),
                    [0., 0., 160., 80.],
                    [80, 40],
                );
                f.record(
                    image::RgbImage::from_fn(160, 80, |x, y| image::Rgb([x as u8, y as u8, 12])),
                    &mut out,
                );
                f.publish(&mut out);
                json!({})
            })
            .await;
            let orig = json!({"frame_id":out["frame_id"]});
            let mut crop_a_out = json!({});
            let mut crop_b_out = json!({});
            scope(&ctx, &orig, async {
                let f = Frame::for_crop("crop-test", "visible").unwrap();
                assert!(Frame::for_crop("crop-test", "other").is_err());
                let mut child_a = Frame::new(
                    "crop-test".into(),
                    "visible".into(),
                    [10., 20., 64., 32.],
                    [128, 64],
                );
                child_a.inherit(&f);
                child_a.publish(&mut crop_a_out);

                let mut child_b = Frame::new(
                    "crop-test".into(),
                    "visible".into(),
                    [90., 10., 60., 40.],
                    [120, 80],
                );
                child_b.inherit(&f);
                child_b.publish(&mut crop_b_out);

                // Overview frame_id still resolves cleanly after sibling crops A and B.
                let resolved_orig = Frame::latest("crop-test", "visible").unwrap();
                assert_eq!(resolved_orig.id, out["frame_id"].as_str().unwrap());

                let base = Frame::for_crop("crop-test", "visible").unwrap();
                let sibling = base.extract([90., 10., 60., 40.]).unwrap();
                assert_eq!(sibling.get_pixel(0, 0).0, [90, 10, 12]);
                assert!(base.extract([159., 0., 60., 40.]).is_none());
                reset_pixels();
                assert!(base.pixels().is_none());
                json!({})
            })
            .await;

            // Crop A frame_id still resolves cleanly after crop B was published.
            let crop_a_args = json!({"frame_id": crop_a_out["frame_id"]});
            scope(&ctx, &crop_a_args, async {
                let resolved_a = Frame::latest("crop-test", "visible").unwrap();
                assert_eq!(resolved_a.id, crop_a_out["frame_id"].as_str().unwrap());
                assert_eq!(resolved_a.source, [10., 20., 64., 32.]);
                json!({})
            })
            .await;

            // Wrong/unknown explicit frame_id is still rejected.
            scope(&ctx, &json!({"frame_id": "nonexistent-frame"}), async {
                assert!(Frame::latest("crop-test", "visible").is_err());
                json!({})
            })
            .await;

            // Publishing a fresh full capture (new origin) invalidates overview and sibling crops.
            scope(&ctx, &json!({}), async {
                let fresh = Frame::new(
                    "crop-test".into(),
                    "visible".into(),
                    [0., 0., 160., 80.],
                    [80, 40],
                );
                fresh.publish(&mut json!({}));
                json!({})
            })
            .await;
            scope(&ctx, &crop_a_args, async {
                assert!(Frame::latest("crop-test", "visible").is_err());
                json!({})
            })
            .await;
            scope(&ctx, &orig, async {
                assert!(Frame::latest("crop-test", "visible").is_err());
                json!({})
            })
            .await;

            TURN.scope(
                control::Session::new(None, None),
                scope(&ctx, &orig, async {
                    assert!(Frame::for_crop("crop-test", "visible").is_err());
                    json!({})
                }),
            )
            .await;
        })
        .await;
    }

    #[tokio::test]
    async fn approvals_and_intents_are_target_bound() {
        let settings = gestu_storage::settings::AppSettings::new(std::sync::Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        let ctx = crate::tests::test_context(
            settings,
            std::env::temp_dir().join(Uuid::new_v4().to_string()),
        );
        let args = json!({"intent_id":"one"});
        scope(&ctx, &args, async {
            bind_target("test", "doc").unwrap();
            assert!(bind_target("other", "doc").is_err());
            assert!(bind_target("test", "new").is_err());
            claim("test", None, "click").unwrap();
            json!({})
        })
        .await;
        scope(&ctx, &args, async {
            assert!(claim("test", None, "click").is_err());
            json!({})
        })
        .await;
    }
}
