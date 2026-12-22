//! The same frame and input contract for the embedded and external engines.
use base64::Engine as _;
use gestu_tools::{
    browser::{BrowserPointerAction, BrowserScreenshotRegion},
    control::{self, Frame},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

pub const VIEW: &str = r#"
const v = window.visualViewport;
return {w:innerWidth,h:innerHeight,x:scrollX,y:scrollY,dpr:devicePixelRatio,scale:v?v.scale:1,
  doc:performance.timeOrigin,url:location.href,title:document.title,
  private:!!document.querySelector('input[type=password]:focus,input[autocomplete=one-time-code]:focus'),
  visible:document.visibilityState==='visible'};
"#;
pub const SETTLE: &str = r#"
return await new Promise(resolve=>{
  let stable=0,done=false;
  const changes=new MutationObserver(()=>{stable=0});
  changes.observe(document,{childList:true,subtree:true,attributes:true,characterData:true});
  function finish(v){if(done)return;done=true;changes.disconnect();clearTimeout(limit);resolve(v)}
  const limit=setTimeout(()=>finish('deadline'),240);
  function tick(){if(done)return;if(document.readyState!=='loading'&&++stable>=2)finish('ready');else requestAnimationFrame(tick)}
  requestAnimationFrame(tick)
});
"#;

#[derive(Clone)]
pub struct View {
    pub surface: String,
    pub stamp: String,
    state: Value,
    w: f64,
    h: f64,
}
pub struct Plan {
    pub params: Value,
    source: [f64; 4],
    zoom: Option<f64>,
    parent: Option<Frame>,
    limit: u32,
    quality: u8,
}
impl View {
    pub fn new(surface: String, v: Value) -> Result<Self, String> {
        let w = v["w"]
            .as_f64()
            .filter(|w| *w > 0.)
            .ok_or("Missing viewport width")?;
        let h = v["h"]
            .as_f64()
            .filter(|h| *h > 0.)
            .ok_or("Missing viewport height")?;
        if v["private"] == true {
            return Err("Authentication field focused. Pause for manual entry.".into());
        }
        if v["scale"].as_f64().is_some_and(|s| (s - 1.).abs() > 0.001) {
            return Err("Reset pinch zoom before coordinate input".into());
        }
        let stamp = json!([
            v["doc"], v["url"], w, h, v["x"], v["y"], v["dpr"], v["scale"]
        ])
        .to_string();
        Ok(Self {
            surface,
            stamp,
            state: v,
            w,
            h,
        })
    }
    fn frame(&self, space: &str) -> Result<Option<Frame>, String> {
        if !matches!(space, "screenshot" | "viewport") {
            return Err("Unknown coordinate space".into());
        }
        if space == "screenshot" || control::explicit().is_some() {
            return Frame::latest(&self.surface, &self.stamp).map(Some);
        }
        Ok(None)
    }
    pub fn bind(&self) -> Result<(), String> {
        control::bind_target(&self.surface, &self.stamp)
    }
    pub fn claim_action(&self, action: &str) -> Result<(), String> {
        self.bind()?;
        let frame = self.frame("viewport")?;
        control::claim(&self.surface, frame.as_ref(), action)?;
        invalidate();
        Ok(())
    }
    pub fn coords(
        &self,
        a: &BrowserPointerAction,
    ) -> Result<(f64, f64, Option<(f64, f64)>), String> {
        self.bind()?;
        let frame = self.frame(&a.coord_space)?;
        let map = |x, y| -> Result<(f64, f64), String> {
            if a.coord_space == "screenshot" {
                return frame.as_ref().ok_or("Missing frame")?.map(x, y);
            }
            if !(0.0..self.w).contains(&x) || !(0.0..self.h).contains(&y) {
                return Err("Outside viewport".into());
            }
            Ok((x, y))
        };
        let (x, y) = map(a.x, a.y)?;
        let end = match (a.end_x, a.end_y) {
            (None, None) => None,
            (Some(x), Some(y)) => Some(map(x, y)?),
            _ => return Err("Both drag endpoints are required".into()),
        };
        control::claim(
            &self.surface,
            frame.as_ref(),
            &format!("{x}:{y}:{end:?}:{}:{}:{}", a.button, a.hover_only, a.double),
        )?;
        invalidate();
        Ok((x, y, end))
    }
    pub fn plan(
        &self,
        region: Option<&BrowserScreenshotRegion>,
        (limit, q): (u32, u8),
    ) -> Result<Plan, String> {
        let mut parent = None;
        let (source, zoom) = if let Some(r) = region {
            let frame = if r.coord_space == "screenshot" {
                Some(Frame::for_crop(&self.surface, &self.stamp)?)
            } else {
                self.frame(&r.coord_space)?
            };
            let (x, y, w, h) = if r.coord_space == "screenshot" {
                let f = frame.ok_or("Missing frame")?;
                let (x, y) = f.map(r.x, r.y)?;
                if control::explicit().is_some() {
                    parent = Some(f.clone());
                }
                (x, y, r.width * f.scale().0, r.height * f.scale().1)
            } else {
                (r.x, r.y, r.width, r.height)
            };
            if !(0.0..self.w).contains(&x) || !(0.0..self.h).contains(&y) || w <= 0. || h <= 0. {
                return Err("Invalid crop".into());
            }
            let (w, h) = (w.min(self.w), h.min(self.h));
            let x = if r.centered {
                (x - w / 2.).clamp(0., self.w - w)
            } else {
                x
            };
            let y = if r.centered {
                (y - h / 2.).clamp(0., self.h - h)
            } else {
                y
            };
            (
                [x, y, w.min(self.w - x), h.min(self.h - y)],
                Some(r.zoom.clamp(1., 4.)),
            )
        } else {
            ([0., 0., self.w, self.h], None)
        };
        let [x, y, w, h] = source;
        let dpr = self.state["dpr"].as_f64().unwrap_or(1.).max(0.1);
        let scale = zoom
            .unwrap_or_else(|| ((limit.max(2048) as f64) / (w.max(h) * dpr)).min(1.))
            .min(4096. / (w.max(h) * dpr));
        let params = json!({"format":"jpeg","quality":90,"fromSurface":true,
            "captureBeyondViewport":false,"clip":{"x":x+self.state["x"].as_f64().unwrap_or(0.),"y":y+self.state["y"].as_f64().unwrap_or(0.),"width":w,"height":h,"scale":scale}});
        Ok(Plan {
            params,
            source,
            zoom,
            parent,
            limit,
            quality: q,
        })
    }
    // A historic frame may supply sibling crops, never a pointer action.
    pub fn crop(
        &self,
        plan: &Plan,
        grid: bool,
        dir: &Path,
        engine: &str,
    ) -> Result<Option<Value>, String> {
        let (Some(parent), Some(zoom)) = (&plan.parent, plan.zoom) else {
            return Ok(None);
        };
        let Some(rgb) = parent.extract(plan.source) else {
            return Ok(None);
        };
        let dpr = self.state["dpr"].as_f64().unwrap_or(1.);
        let [_, _, w, h] = plan.source;
        let scale = (zoom * dpr).min(4096. / w.max(h));
        let img = image::imageops::resize(
            &rgb,
            ((w * scale).round() as u32).max(1),
            ((h * scale).round() as u32).max(1),
            image::imageops::FilterType::Lanczos3,
        );
        self.encode(plan, grid, dir, engine, img, Some(parent))
            .map(Some)
    }
    pub fn finish(
        &self,
        plan: Plan,
        grid: bool,
        dir: &Path,
        engine: &str,
        data: Value,
    ) -> Result<Value, String> {
        control::check()?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data["data"].as_str().ok_or("No screenshot data")?)
            .map_err(|e| e.to_string())?;
        let rgb = image::load_from_memory(&bytes)
            .map_err(|e| e.to_string())?
            .into_rgb8();
        self.encode(&plan, grid, dir, engine, rgb, None)
    }
    fn encode(
        &self,
        plan: &Plan,
        grid: bool,
        dir: &Path,
        engine: &str,
        rgb: image::RgbImage,
        parent: Option<&Frame>,
    ) -> Result<Value, String> {
        control::check()?;
        let [x, y, w, h] = plan.source;
        let mut output = if plan.zoom.is_none() && rgb.width().max(rgb.height()) > plan.limit {
            image::DynamicImage::ImageRgb8(rgb.clone())
                .resize(
                    plan.limit,
                    plan.limit,
                    image::imageops::FilterType::CatmullRom,
                )
                .into_rgb8()
        } else {
            rgb.clone()
        };
        if grid {
            gestu_tools::browser::draw_coordinate_grid(&mut output, x, y, w, h);
        }
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut bytes,
            if grid || plan.zoom.is_some() {
                90
            } else {
                plan.quality
            },
        )
        .encode_image(&output)
        .map_err(|e| e.to_string())?;
        let (iw, ih) = output.dimensions();
        let path = control::put_image(dir, "browser", bytes)?;
        let mut out = json!({"success":true,"browser_engine":engine,"capture_method":engine,"path":path,"_inline_image_path":path,
            "width":iw,"height":ih,"viewport_width":self.w,"viewport_height":self.h,"url":self.state["url"],"title":self.state["title"],
            "scroll_x":self.state["x"],"scroll_y":self.state["y"],"grid_overlay":grid,
            "zoomed":plan.zoom.is_some(),"zoom_scale":plan.zoom,"clip_x":x,"clip_y":y,"clip_width":w,"clip_height":h});
        let mut frame = Frame::new(
            self.surface.clone(),
            self.stamp.clone(),
            plan.source,
            [iw, ih],
        );
        if let Some(parent) = parent {
            frame.inherit(parent);
            out["crop_source"] = json!(parent.id)
        } else {
            frame.record(rgb, &mut out);
        }
        frame.publish(&mut out);
        Ok(out)
    }
    pub fn motion(
        &self,
        a: &BrowserPointerAction,
        x: f64,
        y: f64,
    ) -> Result<Option<(control::VisualTarget, Value)>, String> {
        if !control::tracking() {
            return Ok(None);
        }
        if a.end_x.is_some()
            || a.hover_only
            || a.double
            || a.button != "left"
            || self.state["visible"] != true
        {
            return Err("Tracking requires a visible tab and one left click".into());
        }
        let frame = Frame::latest(&self.surface, &self.stamp)?;
        let target = frame.tracker(x, y)?;
        let [l, t, w, h] = target.area;
        let scale = target.size.0 as f64 / (w * self.state["dpr"].as_f64().unwrap_or(1.));
        let params = json!({"format":"jpeg","quality":90,"fromSurface":true,"captureBeyondViewport":false,
            "clip":{"x":l+self.state["x"].as_f64().unwrap_or(0.),"y":t+self.state["y"].as_f64().unwrap_or(0.),"width":w,"height":h,"scale":scale}});
        Ok(Some((target, params)))
    }
    pub fn locate(
        &self,
        target: &control::VisualTarget,
        data: &Value,
        now: &Value,
    ) -> Result<(f64, f64), String> {
        if !self.same(now) || now["visible"] != true {
            return Err("Tab changed during tracking".into());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data["data"].as_str().ok_or("Missing tracking image")?)
            .map_err(|e| e.to_string())?;
        let rgb = image::load_from_memory(&bytes)
            .map_err(|e| e.to_string())?
            .into_rgb8();
        target.locate(&rgb)
    }
    pub fn same(&self, v: &Value) -> bool {
        Self::new(self.surface.clone(), v.clone()).is_ok_and(|other| other.stamp == self.stamp)
    }
    // No network or model requests. The producer owns one tab and expires with its turn.
    pub fn watch<F, Fut>(&self, params: &Value, fetch: F) -> Option<Value>
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(Value, Value), String>> + Send + 'static,
    {
        let lease = control::watch()?;
        if self.state["visible"] != true {
            return None;
        }
        let key = format!(
            "{}:{}:{}:{params}",
            control::owner(),
            self.surface,
            self.stamp
        );
        let mut slot = FEED.lock().ok()?;
        let until = Instant::now() + Duration::from_secs(15);
        if let Some(f) = slot.as_mut().filter(|f| f.key == key) {
            f.until = until;
            return f
                .latest
                .take()
                .filter(|(t, _)| t.elapsed() < Duration::from_millis(110))
                .map(|(_, v)| v);
        }
        let id = uuid::Uuid::new_v4();
        *slot = Some(Feed {
            id,
            key,
            until,
            latest: None,
        });
        let view = self.clone();
        tokio::spawn(async move {
            let mut last = 0;
            let mut delay = 80;
            loop {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if !lease.valid() || !current(id) {
                    break;
                }
                let start = Instant::now();
                let Ok((state, shot)) = fetch().await else {
                    break;
                };
                if !lease.valid() || !view.same(&state) || state["visible"] != true {
                    break;
                }
                let mut slot = FEED.lock().unwrap_or_else(|e| e.into_inner());
                let Some(f) = slot.as_mut().filter(|f| f.id == id) else {
                    break;
                };
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                use std::hash::{Hash, Hasher};
                shot["data"].as_str().hash(&mut hash);
                let code = hash.finish();
                delay = if code == last {
                    200
                } else {
                    75u64
                        .saturating_sub(start.elapsed().as_millis() as u64)
                        .max(10)
                };
                last = code;
                f.latest = Some((start, shot));
            }
            if let Ok(mut slot) = FEED.lock()
                && slot.as_ref().is_some_and(|f| f.id == id)
            {
                *slot = None
            }
        });
        None
    }
}
struct Feed {
    id: uuid::Uuid,
    key: String,
    until: Instant,
    latest: Option<(Instant, Value)>,
}
static FEED: Mutex<Option<Feed>> = Mutex::new(None);
pub fn invalidate() {
    if let Ok(mut slot) = FEED.lock() {
        *slot = None
    }
}
fn current(id: uuid::Uuid) -> bool {
    FEED.lock().is_ok_and(|s| {
        s.as_ref()
            .is_some_and(|f| f.id == id && f.until > Instant::now())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn move_lock_reprojects_scaled_jpeg_and_rejects_stale_document() {
        let state = json!({"doc":33,"url":"https://example.test/","w":960,"h":540,"x":0,"y":0,"visible":true,"dpr":1.});
        let view = View::new("test-visual".into(), state.clone()).unwrap();
        let im = |cx: u32| {
            image::RgbImage::from_fn(960, 540, |x, y| {
                let color = if x.abs_diff(cx) < 53 && y.abs_diff(210) < 30 {
                    [30, 100, 69]
                } else {
                    [200, 220, 230]
                };
                image::Rgb(color)
            })
        };
        let session = gestu_llm::control::Session::new(None, None);
        gestu_llm::control::TURN
            .scope(session, async {
                let frame = Frame::new(
                    view.surface.clone(),
                    view.stamp.clone(),
                    [0., 0., 960., 540.],
                    [480, 270],
                );
                frame.record(im(186), &mut json!({}));
                let (x, y) = frame.map(93., 105.).unwrap();
                let lock = frame.tracker(x, y).unwrap();
                let mut jpeg = vec![];
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
                    .encode_image(&im(810))
                    .unwrap();
                let data = json!({"data":base64::engine::general_purpose::STANDARD.encode(jpeg)});
                let (px, py) = view.locate(&lock, &data, &state).unwrap();
                assert!((px - 810.).abs() < 10. && (py - 210.).abs() < 10.);
                let mut moved = state.clone();
                moved["doc"] = json!(36);
                assert!(view.locate(&lock, &data, &moved).is_err());
                let mut hidden = state.clone();
                hidden["visible"] = json!(false);
                assert!(view.locate(&lock, &data, &hidden).is_err());
            })
            .await;
    }
    #[test]
    fn nested_crop_scroll_and_document_changes() {
        let state = json!({"doc":7,"w":1200,"h":800,"x":0,"y":144,"dpr":1.25});
        let v = View::new("test:tab".into(), state.clone()).unwrap();
        let mut image = json!({});
        Frame::new(
            v.surface.clone(),
            v.stamp.clone(),
            [400., 250., 200., 100.],
            [600, 300],
        )
        .publish(&mut image);
        let r = BrowserScreenshotRegion {
            x: 150.,
            y: 60.,
            width: 120.,
            height: 90.,
            centered: false,
            coord_space: "screenshot".into(),
            zoom: 2.,
        };
        let plan = v.plan(Some(&r), (1920, 86)).unwrap();
        assert_eq!(plan.source, [450., 270., 40., 30.]);
        assert_eq!(plan.params["clip"]["y"], 414.);
        for key in ["doc", "dpr", "x", "y", "w", "h"] {
            let mut other = state.clone();
            other[key] = json!(9999);
            assert!(!v.same(&other));
        }
        let a = BrowserPointerAction {
            x: 150.,
            y: 60.,
            end_x: None,
            end_y: None,
            coord_space: "screenshot".into(),
            button: "left".into(),
            double: false,
            hover_only: false,
        };
        assert_eq!(v.coords(&a).unwrap(), (450., 270., None));
        assert!(v.coords(&a).is_err());
    }

    #[test]
    fn overview_1080p_preserves_full_resolution_and_exact_scale() {
        let state = json!({"doc":9,"url":"https://example.test/","title":"Metrics","w":1920,"h":1080,"x":0,"y":0,"dpr":1.});
        let view = View::new("test:1080p".into(), state).unwrap();
        let plan = view.plan(None, (1920, 86)).unwrap();
        let mut jpeg = Vec::new();
        let img = image::RgbImage::from_pixel(1920, 1080, image::Rgb([24, 32, 48]));
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode_image(&img)
            .unwrap();
        let dir = std::env::temp_dir().join(format!("gestu-vision-{}", uuid::Uuid::new_v4()));
        let out = view
            .finish(
                plan,
                false,
                &dir,
                "webview2",
                json!({"data": base64::engine::general_purpose::STANDARD.encode(jpeg)}),
            )
            .unwrap();
        assert_eq!(out["width"], 1920);
        assert_eq!(out["height"], 1080);
        assert_eq!(out["scale_x"], 1.0);
        assert_eq!(out["scale_y"], 1.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
