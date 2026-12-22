//! Physical display coordinates throughout. Only the requested rectangle is read by GDI.
use super::*;
use crate::control::{self, Frame};
use crate::tracking::Thumbnail;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{
        ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR,
        MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
    },
    Storage::Xps::{PRINT_WINDOW_FLAGS, PW_CLIENTONLY, PrintWindow},
    UI::{
        HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::*,
    },
};

type Area = [i32; 4];
const WGC_ONESHOT_TIMEOUT: Duration = Duration::from_millis(280);
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(45);
const MAX_WAIT_FOR_CHANGE_MS: u64 = 5000;
const PW_RENDERFULLCONTENT_FLAG: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

#[allow(dead_code)]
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

fn format_display_stamp(
    virtual_screen: [i32; 4],
    monitor_count: i32,
    monitors: &mut [(i32, i32, i32, i32, u32, u32)],
) -> String {
    monitors.sort_unstable();
    format!("v:{virtual_screen:?};n:{monitor_count};m:{monitors:?}")
}

/// Stable display geometry/DPI configuration stamp.
/// Deliberately excludes `GetLastInputInfo()` and foreground HWND so planned multi-step
/// input sequences do not self-invalidate frames, while display/DPI layout changes still do.
pub fn stamp() -> String {
    unsafe {
        let virtual_screen = [
            SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
            SM_CXVIRTUALSCREEN,
            SM_CYVIRTUALSCREEN,
        ]
        .map(|id| GetSystemMetrics(id));
        let monitor_count = GetSystemMetrics(SM_CMONITORS);
        let mut monitors: Vec<(i32, i32, i32, i32, u32, u32)> = Vec::new();
        unsafe extern "system" fn enum_monitor(
            hmon: HMONITOR,
            _: HDC,
            _: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            unsafe {
                let list = &mut *(lparam.0 as *mut Vec<(i32, i32, i32, i32, u32, u32)>);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(hmon, &mut info).as_bool() {
                    let r = info.rcMonitor;
                    let (mut dx, mut dy) = (96u32, 96u32);
                    let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                    list.push((r.left, r.top, r.right - r.left, r.bottom - r.top, dx, dy));
                }
                BOOL(1)
            }
        }
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor),
            LPARAM((&mut monitors as *mut Vec<_>) as isize),
        );
        format_display_stamp(virtual_screen, monitor_count, &mut monitors)
    }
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

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDc(HDC);
impl Drop for MemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct GdiBitmap(HBITMAP);
impl Drop for GdiBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct SelectedObj(HDC, HGDIOBJ);
impl Drop for SelectedObj {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.1.is_invalid() {
            unsafe {
                SelectObject(self.0, self.1);
            }
        }
    }
}

struct ComApartment(bool);
impl ComApartment {
    fn init() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Self(ok)
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn read_dib_bgra(mem: HDC, bmp: HBITMAP, w: i32, h: i32) -> Result<Vec<u8>, String> {
    if w <= 0 || h <= 0 || w as i64 * h as i64 > 40_000_000 {
        return Err("Invalid capture size".into());
    }
    let mut bytes = vec![0u8; w as usize * h as usize * 4];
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
    let lines = unsafe {
        GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(bytes.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if lines != h {
        return Err("Display read failed or was incomplete".into());
    }
    Ok(bytes)
}

fn grab([x, y, sw, sh]: Area, w: i32, h: i32) -> Result<Vec<u8>, String> {
    use windows::Win32::Graphics::Gdi::{HALFTONE, SetBrushOrgEx, SetStretchBltMode, StretchBlt};
    if w <= 0 || h <= 0 || w as i64 * h as i64 > 40_000_000 {
        return Err("Invalid capture size".into());
    }
    unsafe {
        let screen = ScreenDc(GetDC(None));
        if screen.0.is_invalid() {
            return Err("Desktop unavailable".into());
        }
        let mem = MemDc(CreateCompatibleDC(Some(screen.0)));
        let bmp = GdiBitmap(CreateCompatibleBitmap(screen.0, w, h));
        if mem.0.is_invalid() || bmp.0.is_invalid() {
            return Err("Display read failed or was incomplete".into());
        }
        let ok = {
            let old = SelectedObj(mem.0, SelectObject(mem.0, bmp.0.into()));
            !old.1.is_invalid()
                && if (w, h) == (sw, sh) {
                    BitBlt(mem.0, 0, 0, w, h, Some(screen.0), x, y, SRCCOPY).is_ok()
                } else {
                    let mode = SetStretchBltMode(mem.0, HALFTONE);
                    let _ = SetBrushOrgEx(mem.0, 0, 0, None);
                    mode != 0
                        && StretchBlt(mem.0, 0, 0, w, h, Some(screen.0), x, y, sw, sh, SRCCOPY)
                            .as_bool()
                }
        };
        if !ok {
            return Err("Display read failed or was incomplete".into());
        }
        read_dib_bgra(mem.0, bmp.0, w, h)
    }
}

fn is_blank_bgra(buf: &[u8]) -> bool {
    let pixels = buf.len() / 4;
    if pixels == 0 {
        return true;
    }
    let step = (pixels / 2048).max(1);
    (0..pixels).step_by(step).all(|i| {
        let p = i * 4;
        buf[p] == 0 && buf[p + 1] == 0 && buf[p + 2] == 0
    })
}

fn crop_bgra(raw: Vec<u8>, surface: Area, requested: Area) -> Result<(Vec<u8>, Area), String> {
    let [sl, st, sw, sh] = surface;
    let [rx, ry, rw, rh] = requested;
    if sw <= 0 || sh <= 0 || rw <= 0 || rh <= 0 {
        return Err("Invalid capture size".into());
    }
    let expected = (sw as usize)
        .checked_mul(sh as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("Invalid capture size")?;
    if raw.len() != expected {
        return Err("Invalid pixel buffer".into());
    }
    if requested == surface {
        return Ok((raw, surface));
    }
    let ox = (rx - sl).clamp(0, sw - 1);
    let oy = (ry - st).clamp(0, sh - 1);
    let cw = rw.min(sw - ox).max(1);
    let ch = rh.min(sh - oy).max(1);
    let actual = [sl + ox, st + oy, cw, ch];
    if actual == surface {
        return Ok((raw, surface));
    }
    let row_bytes = cw as usize * 4;
    let mut crop = Vec::with_capacity(row_bytes * ch as usize);
    for row in oy..oy + ch {
        let offset = (row as usize * sw as usize + ox as usize) * 4;
        crop.extend_from_slice(&raw[offset..offset + row_bytes]);
    }
    Ok((crop, actual))
}

fn print_window_capture(
    hwnd: HWND,
    flags: PRINT_WINDOW_FLAGS,
    client_only: bool,
) -> Result<(Vec<u8>, Area), String> {
    unsafe {
        let surface = if client_only {
            let mut cr = RECT::default();
            GetClientRect(hwnd, &mut cr).map_err(|e| e.to_string())?;
            let mut pt = POINT { x: 0, y: 0 };
            if !ClientToScreen(hwnd, &mut pt).as_bool() {
                return Err("ClientToScreen failed".into());
            }
            [pt.x, pt.y, cr.right - cr.left, cr.bottom - cr.top]
        } else {
            let mut wr = RECT::default();
            GetWindowRect(hwnd, &mut wr).map_err(|e| e.to_string())?;
            [wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top]
        };
        let [_, _, w, h] = surface;
        if w <= 0 || h <= 0 || w as i64 * h as i64 > 40_000_000 {
            return Err("Invalid window capture size".into());
        }
        let screen = ScreenDc(GetDC(None));
        if screen.0.is_invalid() {
            return Err("Desktop unavailable".into());
        }
        let mem = MemDc(CreateCompatibleDC(Some(screen.0)));
        let bmp = GdiBitmap(CreateCompatibleBitmap(screen.0, w, h));
        if mem.0.is_invalid() || bmp.0.is_invalid() {
            return Err("Failed to allocate window capture surface".into());
        }
        let printed = {
            let old = SelectedObj(mem.0, SelectObject(mem.0, bmp.0.into()));
            !old.1.is_invalid() && PrintWindow(hwnd, mem.0, flags).as_bool()
        };
        if !printed {
            return Err("PrintWindow failed".into());
        }
        let bgra = read_dib_bgra(mem.0, bmp.0, w, h)?;
        Ok((bgra, surface))
    }
}

fn is_unoccluded(w: &target::Window, [x, y, width, height]: Area) -> bool {
    if width <= 0 || height <= 0 {
        return false;
    }
    let cx = x + width / 2;
    let cy = y + height / 2;
    if !w.contains((cx, cy)) {
        return false;
    }
    let dx = (width / 5).clamp(0, (width - 1) / 2);
    let dy = (height / 5).clamp(0, (height - 1) / 2);
    let probes = [
        (x + dx, y + dy),
        (x + width - 1 - dx, y + dy),
        (x + dx, y + height - 1 - dy),
        (x + width - 1 - dx, y + height - 1 - dy),
    ];
    probes.into_iter().all(|p| w.contains(p))
}

struct Feed {
    id: uuid::Uuid,
    key: String,
    until: Instant,
    latest: Option<(Instant, Vec<u8>, Area)>,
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
            .filter(|(t, _, a)| t.elapsed() < Duration::from_millis(220) && *a == area)
            .map(|(_, v, _)| v);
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
        let [x, y, _, _] = area;
        let _apartment = ComApartment::init();
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        if let Ok(mut stream) = graphics::Stream::start(monitor) {
            while lease.valid() && stamp() == sig && display(x, y) == Ok(area) {
                let Ok(next) = stream.wait_next(Duration::from_millis(120)) else {
                    break;
                };
                let mut slot = FEED.lock().unwrap_or_else(|e| e.into_inner());
                let Some(feed) = slot
                    .as_mut()
                    .filter(|f| f.id == id && f.until > Instant::now())
                else {
                    break;
                };
                if let Some(frame) = next {
                    let frame_area = [area[0], area[1], frame.width as i32, frame.height as i32];
                    feed.latest = Some((Instant::now(), frame.bgra, frame_area));
                }
            }
        }
        let mut slot = FEED.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|f| f.id == id) {
            *slot = None;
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

struct RawSurface {
    bgra: Vec<u8>,
    surface_area: Area,
    area: Area,
    backend: &'static str,
}

fn window_fallback_pixels(
    w: &target::Window,
    display: Area,
    area: Area,
    wgc_err: Option<&str>,
) -> Result<RawSurface, String> {
    let hwnd = w.handle();
    let mut blank_fallback: Option<RawSurface> = None;

    if let Ok((bgra, surface)) = print_window_capture(hwnd, PW_RENDERFULLCONTENT_FLAG, false) {
        if let Ok((cropped, actual)) = crop_bgra(bgra, surface, area) {
            let surf_area = if area == display { actual } else { display };
            if !is_blank_bgra(&cropped) {
                return Ok(RawSurface {
                    bgra: cropped,
                    surface_area: surf_area,
                    area: actual,
                    backend: "print-window",
                });
            }
            blank_fallback = Some(RawSurface {
                bgra: cropped,
                surface_area: surf_area,
                area: actual,
                backend: "print-window",
            });
        }
    }

    if let Ok((bgra, surface)) = print_window_capture(hwnd, PW_CLIENTONLY, true) {
        if let Ok((cropped, actual)) = crop_bgra(bgra, surface, area) {
            if !is_blank_bgra(&cropped) {
                return Ok(RawSurface {
                    bgra: cropped,
                    surface_area: surface,
                    area: actual,
                    backend: "print-window-client",
                });
            }
        }
    }

    if is_unoccluded(w, area) {
        if let Ok(bgra) = grab(area, area[2], area[3]) {
            if !is_blank_bgra(&bgra) || blank_fallback.is_none() {
                return Ok(RawSurface {
                    bgra,
                    surface_area: display,
                    area,
                    backend: "gdi-window",
                });
            }
        }
    }

    if let Some(fallback) = blank_fallback {
        return Ok(fallback);
    }

    match wgc_err {
        Some(err) => Err(format!(
            "Window capture failed (WGC: {err}; PrintWindow/GDI fallback unavailable). Restore, reveal, or check if the window is elevated."
        )),
        None => Err(
            "No matching window frame. Restore, reveal, or check if the window is elevated.".into(),
        ),
    }
}

struct WindowCaptureSession<'a> {
    window: &'a target::Window,
    display: Area,
    area: Area,
    stream: Option<graphics::Stream>,
    wgc_err: Option<String>,
}

impl<'a> WindowCaptureSession<'a> {
    fn open(window: &'a target::Window, display: Area, area: Area) -> Self {
        match graphics::Stream::window(window.handle()) {
            Ok(stream) => Self {
                window,
                display,
                area,
                stream: Some(stream),
                wgc_err: None,
            },
            Err(e) => Self {
                window,
                display,
                area,
                stream: None,
                wgc_err: Some(e.to_string()),
            },
        }
    }

    fn capture_initial(&mut self) -> Result<RawSurface, String> {
        let mut blank_wgc: Option<RawSurface> = None;
        if let Some(stream) = self.stream.as_mut() {
            let mut deadline = Instant::now() + WGC_ONESHOT_TIMEOUT;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match stream.wait_next(remaining) {
                    Ok(Some(frame)) => {
                        let surface = [
                            self.display[0],
                            self.display[1],
                            frame.width as i32,
                            frame.height as i32,
                        ];
                        let req = if self.area == self.display {
                            surface
                        } else {
                            self.area
                        };
                        let (cropped, actual) = crop_bgra(frame.bgra, surface, req)?;
                        let candidate = RawSurface {
                            bgra: cropped,
                            surface_area: surface,
                            area: actual,
                            backend: "wgc-window",
                        };
                        if !is_blank_bgra(&candidate.bgra) {
                            return Ok(candidate);
                        }
                        if blank_wgc.is_none() {
                            // Give WGC a short grace window for a non-blank second frame before falling back.
                            deadline = deadline.min(Instant::now() + Duration::from_millis(60));
                        }
                        blank_wgc = Some(candidate);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        self.wgc_err = Some(e.to_string());
                        self.stream = None;
                        break;
                    }
                }
            }
            if blank_wgc.is_none() {
                self.stream = None;
            }
        }
        match window_fallback_pixels(
            self.window,
            self.display,
            self.area,
            self.wgc_err.as_deref(),
        ) {
            Ok(fb) if !is_blank_bgra(&fb.bgra) => {
                self.stream = None;
                Ok(fb)
            }
            Ok(fb) => Ok(blank_wgc.unwrap_or(fb)),
            Err(e) => {
                if let Some(wgc) = blank_wgc {
                    Ok(wgc)
                } else {
                    Err(e)
                }
            }
        }
    }

    fn capture_next(&mut self, timeout: Duration) -> Result<Option<RawSurface>, String> {
        if let Some(stream) = self.stream.as_mut() {
            match stream.wait_next(timeout) {
                Ok(Some(frame)) => {
                    let surface = [
                        self.display[0],
                        self.display[1],
                        frame.width as i32,
                        frame.height as i32,
                    ];
                    let req = if self.area == self.display {
                        surface
                    } else {
                        self.area
                    };
                    let (cropped, actual) = crop_bgra(frame.bgra, surface, req)?;
                    return Ok(Some(RawSurface {
                        bgra: cropped,
                        surface_area: surface,
                        area: actual,
                        backend: "wgc-window",
                    }));
                }
                Ok(None) => return Ok(None),
                Err(e) => {
                    self.wgc_err = Some(e.to_string());
                    self.stream = None;
                }
            }
        }
        std::thread::sleep(timeout);
        Ok(Some(window_fallback_pixels(
            self.window,
            self.display,
            self.area,
            self.wgc_err.as_deref(),
        )?))
    }
}

struct MonitorCaptureSession {
    display: Area,
    area: Area,
    stream: Option<graphics::Stream>,
}

impl MonitorCaptureSession {
    fn open(display: Area, area: Area, use_wgc: bool) -> Self {
        let stream = if use_wgc {
            let monitor = unsafe {
                MonitorFromPoint(
                    POINT {
                        x: display[0],
                        y: display[1],
                    },
                    MONITOR_DEFAULTTONULL,
                )
            };
            if monitor.0.is_null() {
                None
            } else {
                graphics::Stream::start(monitor).ok()
            }
        } else {
            None
        };
        Self {
            display,
            area,
            stream,
        }
    }

    fn capture_initial(&mut self) -> Result<RawSurface, String> {
        if let Some(stream) = self.stream.as_mut() {
            match stream.wait_next(WGC_ONESHOT_TIMEOUT) {
                Ok(Some(frame)) => {
                    let surface = [
                        self.display[0],
                        self.display[1],
                        frame.width as i32,
                        frame.height as i32,
                    ];
                    let req = if self.area == self.display {
                        surface
                    } else {
                        self.area
                    };
                    let (cropped, actual) = crop_bgra(frame.bgra, surface, req)?;
                    return Ok(RawSurface {
                        bgra: cropped,
                        surface_area: surface,
                        area: actual,
                        backend: "wgc",
                    });
                }
                Ok(None) | Err(_) => {
                    self.stream = None;
                }
            }
        }
        let bgra = grab(self.area, self.area[2], self.area[3])?;
        Ok(RawSurface {
            bgra,
            surface_area: self.display,
            area: self.area,
            backend: "gdi",
        })
    }

    fn capture_next(&mut self, timeout: Duration) -> Result<Option<RawSurface>, String> {
        if let Some(stream) = self.stream.as_mut() {
            match stream.wait_next(timeout) {
                Ok(Some(frame)) => {
                    let surface = [
                        self.display[0],
                        self.display[1],
                        frame.width as i32,
                        frame.height as i32,
                    ];
                    let req = if self.area == self.display {
                        surface
                    } else {
                        self.area
                    };
                    let (cropped, actual) = crop_bgra(frame.bgra, surface, req)?;
                    return Ok(Some(RawSurface {
                        bgra: cropped,
                        surface_area: surface,
                        area: actual,
                        backend: "wgc",
                    }));
                }
                Ok(None) => return Ok(None),
                Err(_) => {
                    self.stream = None;
                }
            }
        }
        std::thread::sleep(timeout);
        let bgra = grab(self.area, self.area[2], self.area[3])?;
        Ok(Some(RawSurface {
            bgra,
            surface_area: self.display,
            area: self.area,
            backend: "gdi",
        }))
    }
}

struct WaitOutcome<T> {
    frame: T,
    changed: bool,
    changed_region: Option<[u32; 4]>,
    waited_ms: u64,
}

fn wait_for_surface_change<T, F, E, C>(
    prev_thumb: Option<&Thumbnail>,
    wait_ms: u64,
    poll_interval: Duration,
    mut fetch: F,
    mut thumb_of: E,
    mut check_active: C,
) -> Result<WaitOutcome<T>, String>
where
    F: FnMut(Option<Duration>) -> Result<Option<T>, String>,
    E: FnMut(&T) -> Option<Thumbnail>,
    C: FnMut() -> Result<(), String>,
{
    check_active()?;
    let mut latest = fetch(None)?.ok_or_else(|| "Initial capture returned no frame".to_string())?;
    if wait_ms == 0 {
        return Ok(WaitOutcome {
            frame: latest,
            changed: false,
            changed_region: None,
            waited_ms: 0,
        });
    }
    let baseline = thumb_of(&latest);
    if let (Some(prev), Some(base)) = (prev_thumb, baseline.as_ref()) {
        if let Some(region) = prev.delta(base) {
            return Ok(WaitOutcome {
                frame: latest,
                changed: true,
                changed_region: Some(region),
                waited_ms: 0,
            });
        }
    }
    let start = Instant::now();
    let deadline = start + Duration::from_millis(wait_ms);
    loop {
        check_active()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let step = remaining.min(poll_interval);
        let iter_start = Instant::now();
        if let Some(candidate) = fetch(Some(step))? {
            let cand_thumb = thumb_of(&candidate);
            if let (Some(base), Some(cand)) = (baseline.as_ref(), cand_thumb.as_ref()) {
                if let Some(region) = base.delta(cand) {
                    return Ok(WaitOutcome {
                        frame: candidate,
                        changed: true,
                        changed_region: Some(region),
                        waited_ms: start.elapsed().as_millis() as u64,
                    });
                }
            }
            latest = candidate;
            let spent = iter_start.elapsed();
            if spent < step {
                let left = deadline.saturating_duration_since(Instant::now());
                if !left.is_zero() {
                    std::thread::sleep((step - spent).min(left));
                }
            }
        }
    }
    Ok(WaitOutcome {
        frame: latest,
        changed: false,
        changed_region: None,
        waited_ms: start.elapsed().as_millis() as u64,
    })
}

fn bgra_to_rgb(buf: &[u8], w: i32, h: i32) -> Result<image::RgbImage, String> {
    if w <= 0 || h <= 0 {
        return Err("Invalid pixel buffer".into());
    }
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("Invalid pixel buffer")?;
    if buf.len() != expected {
        return Err("Invalid pixel buffer".into());
    }
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for px in buf.chunks_exact(4) {
        rgb.push(px[2]);
        rgb.push(px[1]);
        rgb.push(px[0]);
    }
    image::RgbImage::from_raw(w as u32, h as u32, rgb).ok_or_else(|| "Invalid pixel buffer".into())
}

pub(super) fn locate(lock: &control::VisualTarget) -> Result<(i32, i32), String> {
    let area = lock.area.map(|v| v as i32);
    let (w, h) = (lock.size.0 as i32, lock.size.1 as i32);
    let img = bgra_to_rgb(&grab(area, w, h)?, w, h)?;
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
    let mut owned = if raw.dimensions() == (tw, th) {
        if grid { Some(raw.clone()) } else { None }
    } else {
        let filter = if zoomed {
            image::imageops::FilterType::Lanczos3
        } else {
            image::imageops::FilterType::Triangle
        };
        Some(image::imageops::resize(raw, tw, th, filter))
    };
    if grid {
        let rgb = owned.as_mut().expect("grid requires an owned image buffer");
        crate::browser::draw_coordinate_grid(
            rgb,
            left as f64,
            top as f64,
            width as f64,
            height as f64,
        );
    }
    let img = owned.as_ref().unwrap_or(raw);
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, if zoomed { 90 } else { quality })
        .encode_image(img)
        .map_err(|e| e.to_string())?;
    let (iw, ih) = img.dimensions();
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
    let wait_change_ms = if zoomed {
        0
    } else {
        a["wait_for_change_ms"]
            .as_u64()
            .unwrap_or(0)
            .min(MAX_WAIT_FOR_CHANGE_MS)
    };
    let zoom_req = a["zoom"].as_f64().unwrap_or(2.).clamp(1., 4.);
    let grid = a["grid_overlay"] == true;
    let (limit, quality) = ctx.settings.vision_overview_spec();
    let hot = if window.is_none() && !zoomed && wait_change_ms == 0 && a["fresh"] != true {
        live(d, &sig)
    } else {
        None
    };
    let stored = parent.as_ref().and_then(|f| f.extract(area.map(f64::from)));
    if stored.is_none() {
        parent = None;
    }
    // Look up prior frame pixels only when waiting for change so we can exit early if
    // the UI already transitioned since the last screenshot of the same target.
    let prev_pixels = if wait_change_ms > 0 {
        Frame::for_crop("desktop", &sig).ok().and_then(|prev| {
            let same_window =
                prev.window.as_ref().map(|(w, _)| &w.id) == window.as_ref().map(|(w, _)| &w.id);
            let same_extent = (prev.original[2] - area[2] as f64).abs() <= 16.
                && (prev.original[3] - area[3] as f64).abs() <= 16.;
            if same_window && same_extent {
                prev.pixels()
            } else {
                None
            }
        })
    } else {
        None
    };

    let capture_window = window.clone();
    let turn_session = gestu_llm::control::TURN.try_with(Clone::clone).ok();
    let lease = turn_session.as_ref().map(|s| s.lease());
    let generation = gestu_llm::control::generation();

    let (bytes, iw, ih, raw, actual_surface, actual_area, backend, wait_result) =
        tokio::task::spawn_blocking(move || -> Result<_, String> {
            let check_active = || -> Result<(), String> {
                if lease.as_ref().is_some_and(|l| !l.valid())
                    || generation != gestu_llm::control::generation()
                {
                    return Err("Control interrupted. Observe again before resuming.".into());
                }
                Ok(())
            };

            let (raw, actual_surface, actual_area, backend, wait_result) = if let Some(rgb) = stored
            {
                let b = if capture_window.is_some() {
                    "wgc-window"
                } else if hot.is_some() {
                    "wgc"
                } else {
                    "gdi"
                };
                (rgb, d, area, b, None)
            } else if let Some(buf) = hot {
                let rgb = bgra_to_rgb(&buf, area[2], area[3])?;
                (rgb, d, area, "wgc", None)
            } else {
                let _apartment = ComApartment::init();
                let prev_thumb = prev_pixels.as_deref().and_then(Thumbnail::from_rgb);
                let outcome = if let Some((win, _)) = &capture_window {
                    let mut sess = WindowCaptureSession::open(win, d, area);
                    wait_for_surface_change(
                        prev_thumb.as_ref(),
                        wait_change_ms,
                        WAIT_POLL_INTERVAL,
                        |step| match step {
                            None => sess.capture_initial().map(Some),
                            Some(timeout) => sess.capture_next(timeout),
                        },
                        |surf| {
                            Thumbnail::from_bgra(
                                &surf.bgra,
                                surf.area[2] as u32,
                                surf.area[3] as u32,
                            )
                        },
                        check_active,
                    )?
                } else {
                    let mut sess = MonitorCaptureSession::open(d, area, wait_change_ms > 0);
                    wait_for_surface_change(
                        prev_thumb.as_ref(),
                        wait_change_ms,
                        WAIT_POLL_INTERVAL,
                        |step| match step {
                            None => sess.capture_initial().map(Some),
                            Some(timeout) => sess.capture_next(timeout),
                        },
                        |surf| {
                            Thumbnail::from_bgra(
                                &surf.bgra,
                                surf.area[2] as u32,
                                surf.area[3] as u32,
                            )
                        },
                        check_active,
                    )?
                };
                let surf = outcome.frame;
                let rgb = bgra_to_rgb(&surf.bgra, surf.area[2], surf.area[3])?;
                let wait_meta = (wait_change_ms > 0).then_some((
                    outcome.changed,
                    outcome.changed_region,
                    outcome.waited_ms,
                ));
                (rgb, surf.surface_area, surf.area, surf.backend, wait_meta)
            };

            let [_, _, aw, ah] = actual_area;
            let zoom = zoom_req.min(4096. / aw.max(ah) as f64);
            let (tw, th) = target_dimensions(aw, ah, zoomed, zoom, limit);
            let (bytes, iw, ih) = encode_capture(&raw, tw, th, actual_area, grid, zoomed, quality)?;
            Ok((
                bytes,
                iw,
                ih,
                raw,
                actual_surface,
                actual_area,
                backend,
                wait_result,
            ))
        })
        .await
        .map_err(|e| e.to_string())??;

    control::check()?;
    let mut actual_area = actual_area;
    let mut actual_surface = actual_surface;
    if let Some((win, b)) = &mut window {
        let now = win.bounds()?;
        if now != *b {
            if wait_change_ms > 0
                && now.rect[2].abs_diff(actual_area[2]) <= 16
                && now.rect[3].abs_diff(actual_area[3]) <= 16
            {
                *b = now;
                actual_area[0] = now.rect[0];
                actual_area[1] = now.rect[1];
                actual_surface[0] = now.rect[0];
                actual_surface[1] = now.rect[1];
            } else {
                return Err("Window moved during capture. Observe again.".into());
            }
        }
    } else if display(x, y) != Ok(d) {
        return Err("Display geometry changed during capture. Observe again.".into());
    }

    let [left, top, width, height] = actual_area;
    let mut frame = Frame::new("desktop".into(), sig, actual_area.map(f64::from), [iw, ih]);
    let mut out = json!({
        "success": true,
        "width": iw,
        "height": ih,
        "screen_width": actual_surface[2],
        "screen_height": actual_surface[3],
        "display": actual_surface,
        "grid_overlay": grid,
        "active_window": read_active_window_for(ctx),
        "backend": backend,
        "zoomed": zoomed,
        "clip_x": left,
        "clip_y": top,
        "clip_width": width,
        "clip_height": height,
    });
    if let Some((win, b)) = &window {
        out["window_id"] = json!(win.id);
        out["window_bounds"] = json!(b.rect);
        out["dpi"] = json!(b.dpi);
        frame.stamp = win.id.clone();
    }
    frame.window = window;

    let screenshots_dir = ctx.data_dir.join("screenshots");
    let record_frame = if let Some(parent_frame) = parent {
        frame.inherit(&parent_frame);
        out["crop_source"] = json!(parent_frame.id);
        None
    } else {
        Some(frame.clone())
    };
    let (path, recorded_change, recorded_region) =
        tokio::task::spawn_blocking(move || -> Result<_, String> {
            let run_work = || -> Result<_, String> {
                let path = control::put_image(&screenshots_dir, "desktop", bytes)?;
                let mut delta_out = json!({});
                if let Some(ref f) = record_frame {
                    f.record(raw, &mut delta_out);
                }
                Ok((
                    path,
                    delta_out.get("visual_change").cloned(),
                    delta_out.get("changed_region").cloned(),
                ))
            };
            if let Some(session) = turn_session {
                gestu_llm::control::TURN.sync_scope(session, run_work)
            } else {
                run_work()
            }
        })
        .await
        .map_err(|e| e.to_string())??;

    out["path"] = json!(path);
    out["_inline_image_path"] = json!(path);
    if let Some((waited_changed, waited_region, waited_ms)) = wait_result {
        out["waited_ms"] = json!(waited_ms);
        out["visual_change"] = json!(waited_changed);
        if let Some([rx, ry, rw, rh]) = waited_region {
            out["changed_region"] = json!([
                actual_area[0] as f64 + rx as f64,
                actual_area[1] as f64 + ry as f64,
                rw as f64,
                rh as f64,
            ]);
        }
    } else {
        if let Some(vc) = recorded_change {
            out["visual_change"] = vc;
        }
        if let Some(cr) = recorded_region {
            out["changed_region"] = cr;
        }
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
        let frame_1080 = Frame::new(
            "desktop".into(),
            "sig".into(),
            [0., 0., 1920., 1080.],
            [iw, ih],
        );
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

    #[test]
    fn crop_bgra_handles_content_size_and_border_offsets_without_panic() {
        // Simulate a 10x8 PrintWindow surface at (100, 50) with an invisible 2px border
        // around an extended frame bounds request at (102, 52, 6, 4).
        let (sw, sh) = (10, 8);
        let mut raw = vec![0u8; (sw * sh * 4) as usize];
        for y in 0..sh {
            for x in 0..sw {
                let off = (y * sw + x) as usize * 4;
                raw[off] = x as u8;
                raw[off + 1] = y as u8;
                raw[off + 2] = 77;
                raw[off + 3] = 255;
            }
        }
        let (cropped, actual) = crop_bgra(raw.clone(), [100, 50, sw, sh], [102, 52, 6, 4]).unwrap();
        assert_eq!(actual, [102, 52, 6, 4]);
        assert_eq!(cropped.len(), 6 * 4 * 4);
        assert_eq!(&cropped[0..4], &[2, 2, 77, 255]);
        assert_eq!(
            &cropped[(3 * 6 + 5) * 4..(3 * 6 + 5) * 4 + 4],
            &[7, 5, 77, 255]
        );

        // Simulate WGC ContentSize 1px smaller than requested bounds: clamps cleanly instead of erroring.
        let (clamped, clamped_area) =
            crop_bgra(raw, [100, 50, sw, sh], [100, 50, sw + 2, sh + 2]).unwrap();
        assert_eq!(clamped_area, [100, 50, sw, sh]);
        assert_eq!(clamped.len(), (sw * sh * 4) as usize);
    }

    #[test]
    fn blank_bgra_detects_all_black_and_accepts_non_black_content() {
        let mut buf = vec![0u8; 64 * 64 * 4];
        assert!(is_blank_bgra(&buf));
        // Alpha-only non-zero is still visually black.
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        assert!(is_blank_bgra(&buf));
        // Visible content in the middle makes it non-blank.
        let mid = (32 * 64 + 32) * 4;
        buf[mid + 1] = 180;
        assert!(!is_blank_bgra(&buf));
    }

    #[test]
    fn display_stamp_is_deterministic_and_tracks_geometry_and_dpi() {
        let mut a = [(1920, 0, 1920, 1080, 96, 96), (0, 0, 1920, 1080, 144, 144)];
        let mut b = [(0, 0, 1920, 1080, 144, 144), (1920, 0, 1920, 1080, 96, 96)];
        let sa = format_display_stamp([0, 0, 3840, 1080], 2, &mut a);
        let sb = format_display_stamp([0, 0, 3840, 1080], 2, &mut b);
        assert_eq!(sa, sb);

        let mut dpi_changed = [(0, 0, 1920, 1080, 120, 120), (1920, 0, 1920, 1080, 96, 96)];
        assert_ne!(
            sa,
            format_display_stamp([0, 0, 3840, 1080], 2, &mut dpi_changed)
        );
    }

    #[test]
    fn wait_for_surface_change_compares_against_baseline_and_exits_early_on_change() {
        let solid = |v: u8| {
            let mut b = vec![v; 64 * 64 * 4];
            for px in b.chunks_exact_mut(4) {
                px[3] = 255;
            }
            b
        };
        let base_buf = solid(20);
        let changed_buf = solid(200);

        // Case 1: No prior frame -> waits against t=0 baseline (does NOT return false-positive immediately),
        // then exits early once poll #2 shows a real pixel change.
        let mut polls = 0usize;
        let out = wait_for_surface_change(
            None,
            250,
            Duration::from_millis(10),
            |step| {
                if step.is_none() {
                    Ok(Some(base_buf.clone()))
                } else {
                    polls += 1;
                    if polls < 2 {
                        Ok(Some(base_buf.clone()))
                    } else {
                        Ok(Some(changed_buf.clone()))
                    }
                }
            },
            |buf| Thumbnail::from_bgra(buf, 64, 64),
            || Ok(()),
        )
        .unwrap();
        assert!(out.changed);
        assert_eq!(polls, 2);
        assert_eq!(out.frame, changed_buf);
        assert!(out.changed_region.is_some());

        // Case 2: No prior frame and static surface -> waits until timeout and reports changed == false.
        let static_out = wait_for_surface_change(
            None,
            35,
            Duration::from_millis(10),
            |_| Ok(Some(base_buf.clone())),
            |buf| Thumbnail::from_bgra(buf, 64, 64),
            || Ok(()),
        )
        .unwrap();
        assert!(!static_out.changed);
        assert!(static_out.waited_ms >= 25);

        // Case 3: Prior frame already differs from t=0 baseline -> exits immediately with 0 polls.
        let prev = Thumbnail::from_bgra(&base_buf, 64, 64).unwrap();
        let mut next_calls = 0usize;
        let immediate = wait_for_surface_change(
            Some(&prev),
            250,
            Duration::from_millis(10),
            |step| {
                if step.is_none() {
                    Ok(Some(changed_buf.clone()))
                } else {
                    next_calls += 1;
                    Ok(None)
                }
            },
            |buf| Thumbnail::from_bgra(buf, 64, 64),
            || Ok(()),
        )
        .unwrap();
        assert!(immediate.changed);
        assert_eq!(next_calls, 0);
        assert_eq!(immediate.waited_ms, 0);
    }

    #[test]
    fn encode_capture_without_grid_preserves_exact_pixels_without_resizing() {
        let img = image::RgbImage::from_fn(320, 180, |x, y| {
            image::Rgb([(x % 255) as u8, (y % 255) as u8, 128])
        });
        let (bytes, iw, ih) =
            encode_capture(&img, 320, 180, [0, 0, 320, 180], false, false, 90).unwrap();
        assert_eq!((iw, ih), (320, 180));
        assert!(!bytes.is_empty());
        let (grid_bytes, gw, gh) =
            encode_capture(&img, 320, 180, [0, 0, 320, 180], true, false, 90).unwrap();
        assert_eq!((gw, gh), (320, 180));
        assert_ne!(bytes, grid_bytes);
    }

    #[test]
    fn stamp_stays_valid_for_frames_and_wait_aborts_on_interrupt() {
        let s1 = stamp();
        let s2 = stamp();
        assert!(s1.starts_with("v:"));
        assert_eq!(s1, s2);
        let frame = Frame::new("desktop".into(), s1, [0., 0., 1920., 1080.], [1920, 1080]);
        assert!(frame.validate("desktop", &s2).is_ok());

        let buf = vec![40u8; 32 * 32 * 4];
        let mut checks = 0usize;
        let err = wait_for_surface_change(
            None,
            250,
            Duration::from_millis(10),
            |_| Ok(Some(buf.clone())),
            |b| Thumbnail::from_bgra(b, 32, 32),
            || {
                checks += 1;
                if checks >= 2 {
                    Err("Control interrupted".into())
                } else {
                    Ok(())
                }
            },
        )
        .err()
        .expect("interrupt must abort wait loop");
        assert!(err.contains("interrupted"));
    }
}
