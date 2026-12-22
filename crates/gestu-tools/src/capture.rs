//! Physical display coordinates throughout. Only the requested rectangle is read by GDI.
use super::*;
use crate::control::{self, Frame};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint},
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};
type Area = [i32; 4];

pub fn input_tick() -> Option<u32> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut last = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut last) }
        .as_bool()
        .then_some(last.dwTime)
}
/// For explicit screen clicks, track the window under the pointer separately
/// from the foreground window. An approval UI can temporarily take focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClickTarget {
    window: String,
    root: String,
    root_id: usize,
    display: Area,
}

fn window_key(hwnd: HWND) -> Option<String> {
    unsafe {
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0;
        let mut rect = RECT::default();
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 {
            return None;
        }
        GetWindowRect(hwnd, &mut rect).ok()?;
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut buf);
        Some(format!(
            "{hwnd:?}/{pid}/{rect:?}/{}/{:?}",
            GetDpiForWindow(hwnd),
            &buf[..n as usize]
        ))
    }
}

impl ClickTarget {
    pub fn at((x, y): (i32, i32)) -> Option<Self> {
        unsafe {
            let window = WindowFromPoint(POINT { x, y });
            let root = GetAncestor(window, GA_ROOT);
            Some(Self {
                window: window_key(window)?,
                root: window_key(root)?,
                root_id: root.0 as usize,
                display: display(x, y).ok()?,
            })
        }
    }

    pub fn same_root(&self, p: (i32, i32)) -> bool {
        Self::at(p).is_some_and(|t| t.root == self.root && t.display == self.display)
    }
    pub fn guard(&self, point: (i32, i32), original_focus: &str) -> Result<(), String> {
        control::check()?;
        if Self::at(point).as_ref() != Some(self) {
            return Err("Click target changed. Inspect before continuing.".into());
        }
        unsafe {
            let current = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(current, Some(&mut pid));
            if !current.0.is_null()
                && current.0 as usize != self.root_id
                && pid != std::process::id()
                && focus() != original_focus
            {
                return Err("Another window took focus. Inspect before continuing.".into());
            }
        }
        Ok(())
    }
}

pub fn stamp() -> String {
    format!("{}:{:?}", focus(), input_tick())
}
pub fn focus() -> String {
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut pid = 0;
        let mut rect = RECT::default();
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let _ = GetWindowRect(hwnd, &mut rect);
        format!(
            "{hwnd:?}/{pid}/{rect:?}/{}/{:?}",
            GetDpiForWindow(hwnd),
            [
                SM_XVIRTUALSCREEN,
                SM_YVIRTUALSCREEN,
                SM_CXVIRTUALSCREEN,
                SM_CYVIRTUALSCREEN
            ]
            .map(|id| GetSystemMetrics(id))
        )
    }
}
pub fn display(x: i32, y: i32) -> Result<Area, String> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if monitor.0.is_null() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Err("Point is outside all attached displays".into());
        }
        let r = info.rcMonitor;
        Ok([r.left, r.top, r.right - r.left, r.bottom - r.top])
    }
}

fn grab([x, y, sw, sh]: Area, w: i32, h: i32) -> Result<Vec<u8>, String> {
    use windows::Win32::Graphics::Gdi::{HALFTONE, SetBrushOrgEx, SetStretchBltMode, StretchBlt};
    if w <= 0 || h <= 0 || w as i64 * h as i64 > 40_000_000 {
        return Err("Invalid capture size".into());
    }
    let mut bytes = vec![0u8; w as usize * h as usize * 4];
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("Desktop unavailable".into());
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let mut lines = 0;
        if !mem.is_invalid() && !bmp.is_invalid() {
            let old = SelectObject(mem, bmp.into());
            let ok = !old.is_invalid()
                && if (w, h) == (sw, sh) {
                    BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_ok()
                } else {
                    let mode = SetStretchBltMode(mem, HALFTONE);
                    let _ = SetBrushOrgEx(mem, 0, 0, None);
                    mode != 0
                        && StretchBlt(mem, 0, 0, w, h, Some(screen), x, y, sw, sh, SRCCOPY)
                            .as_bool()
                };
            SelectObject(mem, old);
            if ok {
                let mut info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                lines = GetDIBits(
                    mem,
                    bmp,
                    0,
                    h as u32,
                    Some(bytes.as_mut_ptr().cast()),
                    &mut info,
                    DIB_RGB_COLORS,
                );
            }
        }
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if lines != h {
            return Err("Display read failed or was incomplete".into());
        }
    }
    Ok(bytes)
}

struct Feed {
    id: uuid::Uuid,
    key: String,
    until: Instant,
    latest: Option<(Instant, Vec<u8>)>,
}
static FEED: Mutex<Option<Feed>> = Mutex::new(None);
fn live(area: Area, sig: &str) -> Option<Vec<u8>> {
    let lease = control::watch()?;
    let key = format!("{}:{area:?}:{sig}", control::owner());
    let until = Instant::now() + Duration::from_secs(15);
    let mut slot = FEED.lock().ok()?;
    if let Some(feed) = slot.as_mut().filter(|s| s.key == key) {
        feed.until = until;
        return feed
            .latest
            .take()
            .filter(|(t, _)| t.elapsed() < Duration::from_millis(100))
            .map(|(_, v)| v);
    }
    let id = uuid::Uuid::new_v4();
    *slot = Some(Feed {
        id,
        key,
        until,
        latest: None,
    });
    let sig = sig.to_owned();
    std::thread::spawn(move || {
        let [x, y, w, h] = area;
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        if let Ok(mut stream) = graphics::Stream::start(monitor, w as u32, h as u32) {
            let mut idle = 0u8;
            while lease.valid() && stamp() == sig && display(x, y) == Ok(area) {
                let Ok(next) = stream.next() else { break };
                {
                    let mut slot = FEED.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(feed) = slot
                        .as_mut()
                        .filter(|f| f.id == id && f.until > Instant::now())
                    else {
                        break;
                    };
                    if let Some(bytes) = next {
                        idle = 0;
                        feed.latest = Some((Instant::now(), bytes))
                    } else {
                        idle = idle.saturating_add(1);
                    }
                }
                std::thread::sleep(Duration::from_millis(if idle > 5 { 180 } else { 75 }));
            }
        }
        let mut slot = FEED.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|f| f.id == id) {
            *slot = None;
        }
        if com {
            unsafe { CoUninitialize() }
        }
    });
    None
}
pub fn invalidate() {
    if let Ok(mut slot) = FEED.lock() {
        if let Some(feed) = slot.as_mut() {
            feed.latest = None
        }
    }
}

fn clip(display: Area, x: i32, y: i32, w: f64, h: f64) -> Area {
    [
        x,
        y,
        (w.round() as i32).max(1).min(display[0] + display[2] - x),
        (h.round() as i32).max(1).min(display[1] + display[3] - y),
    ]
}
pub fn sample(x: i32, y: i32) -> Option<Vec<u8>> {
    let d = display(x, y).ok()?;
    let area = clip(d, (x - 24).max(d[0]), (y - 16).max(d[1]), 48., 32.);
    grab(area, area[2], area[3]).ok()
}
fn window_pixels(w: &target::Window, display: Area, area: Area) -> Result<Vec<u8>, String> {
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }
    let _apartment = Apartment(init);
    let [left, top, width, height] = display;
    let mut stream = graphics::Stream::window(w.handle(), width as u32, height as u32)
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        if let Some(raw) = stream.next().map_err(|e| e.to_string())? {
            if area == display {
                return Ok(raw);
            }
            let [x, y, cw, ch] = area;
            let mut crop = Vec::with_capacity((cw * ch * 4) as usize);
            for row in y - top..y - top + ch {
                let offset = ((row * width + x - left) * 4) as usize;
                crop.extend_from_slice(&raw[offset..offset + cw as usize * 4]);
            }
            return Ok(crop);
        }
        if start.elapsed() > Duration::from_millis(900) {
            return Err("No matching window frame. Restore or recapture the window.".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn bgra(mut buf: Vec<u8>, w: i32, h: i32) -> Result<image::RgbImage, String> {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    let img = image::RgbaImage::from_raw(w as u32, h as u32, buf).ok_or("Invalid pixel buffer")?;
    Ok(image::DynamicImage::ImageRgba8(img).into_rgb8())
}
pub(super) fn locate(lock: &control::VisualTarget) -> Result<(i32, i32), String> {
    let area = lock.area.map(|v| v as i32);
    let (w, h) = (lock.size.0 as i32, lock.size.1 as i32);
    let img = bgra(grab(area, w, h)?, w, h)?;
    let (x, y) = lock.locate(&img)?;
    Ok((x.round() as i32, y.round() as i32))
}
fn target_dimensions(width: i32, height: i32, zoomed: bool, zoom: f64, limit: u32) -> (u32, u32) {
    let ratio = if zoomed {
        zoom
    } else {
        (limit as f64 / width.max(height) as f64).min(1.)
    };
    (
        (width as f64 * ratio).round().max(1.) as u32,
        (height as f64 * ratio).round().max(1.) as u32,
    )
}

fn encode_capture(
    raw: &image::RgbImage,
    tw: u32,
    th: u32,
    area: Area,
    grid: bool,
    zoomed: bool,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32), String> {
    let [left, top, width, height] = area;
    let mut rgb = if raw.dimensions() == (tw, th) {
        raw.clone()
    } else {
        let filter = if zoomed {
            image::imageops::FilterType::Lanczos3
        } else {
            image::imageops::FilterType::CatmullRom
        };
        image::imageops::resize(raw, tw, th, filter)
    };
    if grid {
        crate::browser::draw_coordinate_grid(
            &mut rgb,
            left as f64,
            top as f64,
            width as f64,
            height as f64,
        );
    }
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, if zoomed { 90 } else { quality })
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    let (iw, ih) = rgb.dimensions();
    Ok((bytes, iw, ih))
}

pub async fn shot(a: &Value, ctx: &ToolContext) -> Result<Value, String> {
    let _reading = crate::activity::reading();
    if let Some(ms) = a["wait_ms"].as_u64() {
        tokio::time::sleep(Duration::from_millis(ms.min(10000))).await;
    }
    control::check()?;
    let sig = stamp();
    let mut window = if a.get("window_id").is_some() || a.get("window_title").is_some() {
        let win = target::select(a, ctx)?;
        let b = win.bounds()?;
        Some((win, b))
    } else {
        None
    };
    let zoomed = a.get("x").is_some() || a.get("y").is_some();
    let (mut x, mut y) = if zoomed {
        (
            a["x"].as_f64().ok_or("Missing x")?,
            a["y"].as_f64().ok_or("Missing y")?,
        )
    } else if a.get("monitor_x").is_some() || a.get("monitor_y").is_some() {
        (
            a["monitor_x"].as_f64().ok_or("Missing monitor_x")?,
            a["monitor_y"].as_f64().ok_or("Missing monitor_y")?,
        )
    } else {
        (0., 0.)
    };
    let (mut w, mut h) = (
        a["width"].as_f64().unwrap_or(420.),
        a["height"].as_f64().unwrap_or(280.),
    );
    if w <= 0. || h <= 0. {
        return Err("Invalid crop extent".into());
    }
    let mut parent = None;
    if a["coord_space"] == "screenshot" {
        if !zoomed {
            return Err("A frame crop requires x and y".into());
        }
        let f = Frame::for_crop("desktop", &sig)?;
        if control::explicit().is_some() && a["fresh"] != true {
            parent = Some(f.clone());
        }
        if window.is_some() && window != f.window {
            return Err("Window and frame differ".into());
        }
        window = f.window.clone();
        (x, y) = f.map(x, y)?;
        w = (w * f.scale().0).min(f.source[0] + f.source[2] - x);
        h = (h * f.scale().1).min(f.source[1] + f.source[3] - y);
    }
    let (x, y) = (x.floor() as i32, y.floor() as i32);
    let d = match &window {
        Some((_, b)) => {
            if zoomed
                && !(x >= b.rect[0]
                    && x < b.rect[0] + b.rect[2]
                    && y >= b.rect[1]
                    && y < b.rect[1] + b.rect[3])
            {
                return Err("Crop starts outside window".into());
            }
            b.rect
        }
        None => display(x, y)?,
    };
    let area = if zoomed { clip(d, x, y, w, h) } else { d };
    let [left, top, width, height] = area;
    let zoom = a["zoom"]
        .as_f64()
        .unwrap_or(2.)
        .clamp(1., 4.)
        .min(4096. / width.max(height) as f64);
    let grid = a["grid_overlay"] == true;
    let (limit, quality) = ctx.settings.vision_overview_spec();
    let hot = if window.is_none() && !zoomed && a["fresh"] != true {
        live(d, &sig)
    } else {
        None
    };
    let capture_window = window.clone();
    let backend = if window.is_some() {
        "wgc-window"
    } else if hot.is_some() {
        "wgc"
    } else {
        "gdi"
    };
    let stored = parent.as_ref().and_then(|f| f.extract(area.map(f64::from)));
    if stored.is_none() {
        parent = None;
    }
    let (bytes, iw, ih, raw) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let (tw, th) = target_dimensions(width, height, zoomed, zoom, limit);
        let raw = if let Some(rgb) = stored {
            rgb
        } else {
            let buf = match hot {
                Some(b) => b,
                None if capture_window.is_some() => {
                    window_pixels(&capture_window.as_ref().unwrap().0, d, area)?
                }
                None => grab(area, width, height)?,
            };
            bgra(buf, width, height)?
        };
        let (bytes, iw, ih) = encode_capture(&raw, tw, th, area, grid, zoomed, quality)?;
        Ok((bytes, iw, ih, raw))
    })
    .await
    .map_err(|e| e.to_string())??;
    control::check()?;
    if let Some((win, b)) = &window {
        if win.bounds()? != *b {
            return Err("Window moved during capture. Observe again.".into());
        }
    } else if sig != stamp() {
        return Err("Foreground changed during capture. Observe again.".into());
    }
    let path = control::put_image(&ctx.data_dir.join("screenshots"), "desktop", bytes)?;
    let mut out = json!({"success":true,"path":path,"_inline_image_path":path,"width":iw,"height":ih,"screen_width":d[2],"screen_height":d[3],"display":d,"grid_overlay":grid,"active_window":read_active_window(),"backend":backend,"zoomed":zoomed,"clip_x":left,"clip_y":top,"clip_width":width,"clip_height":height});
    let mut frame = Frame::new("desktop".into(), sig, area.map(f64::from), [iw, ih]);
    if let Some((win, b)) = &window {
        out["window_id"] = json!(win.id);
        out["window_bounds"] = json!(b.rect);
        out["dpi"] = json!(b.dpi);
        frame.stamp = win.id.clone();
    }
    frame.window = window;
    if let Some(parent) = parent {
        frame.inherit(&parent);
        out["crop_source"] = json!(parent.id)
    } else {
        frame.record(raw, &mut out);
    }
    frame.publish(&mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_edge() {
        assert_eq!(
            super::clip([-1920, 0, 1920, 1080], -1, 1079, 420., 280.),
            [-1, 1079, 1, 1]
        );
    }

    #[test]
    fn first_pass_1080p_preserves_native_resolution_and_4k_bounds_with_exact_mapping() {
        let settings = gestu_storage::settings::AppSettings::new(std::sync::Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        let (limit, quality) = settings.vision_overview_spec();
        assert_eq!(limit, 1920);
        assert!(quality >= 85);

        // Native 1920x1080 screen stays 1:1 on first pass (never crushed to 1280x720 or 896x504).
        let (tw, th) = target_dimensions(1920, 1080, false, 2.0, limit);
        assert_eq!((tw, th), (1920, 1080));
        let raw_1080 = image::RgbImage::from_fn(1920, 1080, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 200])
        });
        let (bytes, iw, ih) =
            encode_capture(&raw_1080, tw, th, [0, 0, 1920, 1080], false, false, quality).unwrap();
        assert_eq!((iw, ih), (1920, 1080));
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1920, 1080));
        let frame_1080 = Frame::new("desktop".into(), "sig".into(), [0., 0., 1920., 1080.], [iw, ih]);
        assert_eq!(frame_1080.scale(), (1.0, 1.0));
        assert_eq!(frame_1080.map(960., 540.).unwrap(), (960., 540.));

        // 4K (3840x2160) display bounds cleanly to 1920x1080 and preserves exact coordinate mapping.
        let (tw4k, th4k) = target_dimensions(3840, 2160, false, 2.0, limit);
        assert_eq!((tw4k, th4k), (1920, 1080));
        let frame_4k = Frame::new(
            "desktop".into(),
            "sig".into(),
            [-3840., 0., 3840., 2160.],
            [tw4k, th4k],
        );
        assert_eq!(frame_4k.scale(), (2.0, 2.0));
        assert_eq!(frame_4k.map(960., 540.).unwrap(), (-1920., 1080.));
    }
}
