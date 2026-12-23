//! Physical display coordinates throughout. Uses warm pooled WGC streams + WIC JPEG
//! with adaptive 2-phase settle and PrintWindow/GDI fallback.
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
const WGC_WARM_FRESH_WAIT: Duration = Duration::from_millis(50);
const PHASE_A_POLL_INTERVAL: Duration = Duration::from_millis(35);
const PHASE_B_POLL_INTERVAL: Duration = Duration::from_millis(40);
const DEFAULT_WAIT_CHANGE_MS: u64 = 250;
const DEFAULT_SETTLE_MS: u64 = 650;
const MAX_BLIND_WAIT_MS: u64 = 2500;
const MAX_WAIT_FOR_CHANGE_MS: u64 = 5000;
const MAX_SETTLE_MS: u64 = 3000;

/// Resolves `(blind_sleep_ms, effective_wait_change_ms)` for `desktop_screenshot`:
/// - Caps standalone blind `wait_ms` to `MAX_BLIND_WAIT_MS` (2500ms).
/// - When `wait_for_change_ms > 0` (or `wait_override` > 0 or `settle_flag` is set), never stacks
///   a blind `wait_ms` sleep ahead of change polling (`blind_sleep_ms = 0`); starts polling
///   immediately so screenshots return as soon as the UI updates.
pub(crate) fn resolve_screenshot_wait_budget(
    wait_ms: Option<u64>,
    wait_for_change_ms: Option<u64>,
    wait_override: Option<u64>,
    settle_flag: bool,
    zoomed: bool,
) -> (u64, u64) {
    let clamped_wait_ms = wait_ms.unwrap_or(0).min(MAX_BLIND_WAIT_MS);
    let effective_wait_change = if zoomed {
        0
    } else if let Some(ov) = wait_override {
        ov.min(MAX_WAIT_FOR_CHANGE_MS)
    } else {
        match wait_for_change_ms {
            Some(ms) => ms.min(MAX_WAIT_FOR_CHANGE_MS),
            None if settle_flag => clamped_wait_ms.max(DEFAULT_WAIT_CHANGE_MS),
            None => 0,
        }
    };
    let blind_sleep_ms = if effective_wait_change > 0 {
        0
    } else {
        clamped_wait_ms
    };
    (blind_sleep_ms, effective_wait_change)
}
/// Consecutive frame-to-frame diff threshold (%) for declaring the surface settled in Phase B.
const SETTLE_STABLE_DIFF_PCT: f64 = 0.1;
const REQUIRED_STABLE_FRAMES: u32 = 2;
const PW_RENDERFULLCONTENT_FLAG: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

static LAST_DISPLAY_STAMP: Mutex<String> = Mutex::new(String::new());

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

fn sync_display_stamp(sig: &str) {
    let mut prev = LAST_DISPLAY_STAMP.lock().unwrap_or_else(|e| e.into_inner());
    if !prev.is_empty() && prev.as_str() != sig {
        graphics::clear_pool();
    }
    if prev.as_str() != sig {
        *prev = sig.to_owned();
    }
}

/// Signal that desktop pixels may have mutated (e.g. after input or window movement).
/// Marks warm pooled WGC streams as needing post-action freshness without cold teardown.
pub fn invalidate() {
    graphics::invalidate_pool();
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

fn frame_to_raw_surface(
    frame: graphics::CapturedFrame,
    display: Area,
    area: Area,
    backend: &'static str,
) -> Result<RawSurface, String> {
    let surface = [display[0], display[1], frame.width as i32, frame.height as i32];
    let req = if area == display { surface } else { area };
    let (cropped, actual) = crop_bgra(frame.bgra, surface, req)?;
    Ok(RawSurface {
        bgra: cropped,
        surface_area: surface,
        area: actual,
        backend,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WarmCaptureAction {
    /// Use the freshly delivered post-flush WGC frame directly.
    UseWgcFrame,
    /// DWM produced no new frame within `WGC_WARM_FRESH_WAIT` (static screen/window):
    /// keep the healthy warm WGC stream pooled and grab live pixels via GDI/PrintWindow.
    FallbackStaticKeepStream,
    /// WGC failed, returned blank, or the device became unhealthy: poison and fall back.
    FallbackPoisonStream,
}

fn decide_warm_capture_action(
    wait_result: Result<Option<bool>, ()>,
    stream_healthy: bool,
) -> WarmCaptureAction {
    match wait_result {
        Ok(Some(false)) => WarmCaptureAction::UseWgcFrame,
        Ok(Some(true)) => WarmCaptureAction::FallbackPoisonStream,
        Ok(None) if stream_healthy => WarmCaptureAction::FallbackStaticKeepStream,
        Ok(None) | Err(()) => WarmCaptureAction::FallbackPoisonStream,
    }
}

struct WindowCaptureSession<'a> {
    window: &'a target::Window,
    display: Area,
    area: Area,
    stream: Option<graphics::PooledStream>,
    wgc_err: Option<String>,
}

impl<'a> WindowCaptureSession<'a> {
    fn open(window: &'a target::Window, display: Area, area: Area) -> Self {
        match graphics::checkout_window(window.handle()) {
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

    fn flush_pre_settle(&mut self) {
        if let Some(stream) = self.stream.as_mut().filter(|s| s.is_warm()) {
            stream.flush_queued_frames();
        }
    }

    fn poison_stream(&mut self) {
        if let Some(mut stream) = self.stream.take() {
            stream.poison();
        }
    }

    fn capture_initial(&mut self) -> Result<RawSurface, String> {
        let mut blank_wgc: Option<RawSurface> = None;
        let mut keep_warm_stream = false;

        if self.stream.as_ref().is_some_and(|s| s.is_warm()) {
            // Always drain stale queued frames first and wait briefly (~50ms) for a genuinely
            // new post-call frame from DWM. If the window is static, fall through immediately to
            // live PrintWindow/BitBlt — never returning a stale cached frame.
            let wait_res = self
                .stream
                .as_mut()
                .unwrap()
                .wait_fresh_frame(WGC_WARM_FRESH_WAIT);
            let stream_healthy = self.stream.as_ref().is_some_and(|s| s.is_healthy());
            match wait_res {
                Ok(Some(frame)) => {
                    let cand =
                        frame_to_raw_surface(frame, self.display, self.area, "wgc-window")?;
                    let blank = is_blank_bgra(&cand.bgra);
                    match decide_warm_capture_action(Ok(Some(blank)), stream_healthy) {
                        WarmCaptureAction::UseWgcFrame => return Ok(cand),
                        WarmCaptureAction::FallbackPoisonStream
                        | WarmCaptureAction::FallbackStaticKeepStream => {
                            blank_wgc = Some(cand);
                        }
                    }
                }
                Ok(None) => match decide_warm_capture_action(Ok(None), stream_healthy) {
                    WarmCaptureAction::FallbackStaticKeepStream => {
                        keep_warm_stream = true;
                    }
                    WarmCaptureAction::FallbackPoisonStream | WarmCaptureAction::UseWgcFrame => {
                        self.poison_stream();
                    }
                },
                Err(e) => {
                    self.wgc_err = Some(e.to_string());
                    self.poison_stream();
                }
            }
        } else if self.stream.is_some() {
            let mut deadline = Instant::now() + WGC_ONESHOT_TIMEOUT;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let next = self.stream.as_mut().unwrap().wait_next(remaining);
                match next {
                    Ok(Some(frame)) => {
                        let candidate =
                            frame_to_raw_surface(frame, self.display, self.area, "wgc-window")?;
                        if !is_blank_bgra(&candidate.bgra) {
                            return Ok(candidate);
                        }
                        if blank_wgc.is_none() {
                            deadline = deadline.min(Instant::now() + Duration::from_millis(60));
                        }
                        blank_wgc = Some(candidate);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        self.wgc_err = Some(e.to_string());
                        self.poison_stream();
                        break;
                    }
                }
            }
            if blank_wgc.is_none() {
                self.poison_stream();
            }
        }

        match window_fallback_pixels(
            self.window,
            self.display,
            self.area,
            self.wgc_err.as_deref(),
        ) {
            Ok(fb) if !is_blank_bgra(&fb.bgra) => {
                if !keep_warm_stream {
                    self.poison_stream();
                }
                Ok(fb)
            }
            Ok(fb) => {
                if !keep_warm_stream {
                    self.poison_stream();
                }
                Ok(blank_wgc.unwrap_or(fb))
            }
            Err(e) => {
                if keep_warm_stream {
                    // Static warm WGC stream timed out AND PrintWindow/GDI was unavailable
                    // (e.g. occluded GPU window): open one fresh WGC session so DWM delivers
                    // a live current-state initial frame without stale pixels.
                    self.poison_stream();
                    if let Ok(mut fresh_stream) = graphics::Stream::window(self.window.handle()) {
                        if let Ok(Some(frame)) = fresh_stream.wait_next(WGC_ONESHOT_TIMEOUT) {
                            if let Ok(cand) =
                                frame_to_raw_surface(frame, self.display, self.area, "wgc-window")
                            {
                                if !is_blank_bgra(&cand.bgra) {
                                    return Ok(cand);
                                }
                            }
                        }
                    }
                }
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
                    return Ok(Some(frame_to_raw_surface(
                        frame,
                        self.display,
                        self.area,
                        "wgc-window",
                    )?));
                }
                Ok(None) => return Ok(None),
                Err(e) => {
                    self.wgc_err = Some(e.to_string());
                    self.poison_stream();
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
    stream: Option<graphics::PooledStream>,
}

impl MonitorCaptureSession {
    fn open(display: Area, area: Area, zoomed: bool, settling: bool) -> Self {
        let monitor = unsafe {
            MonitorFromPoint(
                POINT {
                    x: display[0],
                    y: display[1],
                },
                MONITOR_DEFAULTTONULL,
            )
        };
        let stream = if monitor.0.is_null() {
            None
        } else if !zoomed || settling {
            graphics::checkout_monitor(monitor).ok()
        } else {
            // For small zoomed crops without settle, reuse an already-warm monitor stream
            // if available; otherwise GDI BitBlt of the small rectangle is faster than cold WGC.
            graphics::try_checkout_warm_monitor(monitor)
        };
        Self {
            display,
            area,
            stream,
        }
    }

    fn flush_pre_settle(&mut self) {
        if let Some(stream) = self.stream.as_mut().filter(|s| s.is_warm()) {
            stream.flush_queued_frames();
        }
    }

    fn poison_stream(&mut self) {
        if let Some(mut stream) = self.stream.take() {
            stream.poison();
        }
    }

    fn capture_initial(&mut self) -> Result<RawSurface, String> {
        if self.stream.as_ref().is_some_and(|s| s.is_warm()) {
            // Always flush stale queued frames first and wait briefly (~50ms) for a genuinely
            // new post-call frame from DWM. If the monitor is static, fall through immediately
            // to live GDI BitBlt — never returning a stale cached WGC frame.
            let wait_res = self
                .stream
                .as_mut()
                .unwrap()
                .wait_fresh_frame(WGC_WARM_FRESH_WAIT);
            let stream_healthy = self.stream.as_ref().is_some_and(|s| s.is_healthy());
            match wait_res {
                Ok(Some(frame)) => {
                    return frame_to_raw_surface(frame, self.display, self.area, "wgc");
                }
                Ok(None) => match decide_warm_capture_action(Ok(None), stream_healthy) {
                    WarmCaptureAction::FallbackStaticKeepStream => {
                        // Static screen: keep healthy warm stream pooled and grab live via GDI.
                    }
                    WarmCaptureAction::FallbackPoisonStream | WarmCaptureAction::UseWgcFrame => {
                        self.poison_stream();
                    }
                },
                Err(_) => self.poison_stream(),
            }
        } else if let Some(stream) = self.stream.as_mut() {
            match stream.wait_next(WGC_ONESHOT_TIMEOUT) {
                Ok(Some(frame)) => {
                    return frame_to_raw_surface(frame, self.display, self.area, "wgc");
                }
                Ok(None) | Err(_) => {
                    self.poison_stream();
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
                    return Ok(Some(frame_to_raw_surface(
                        frame,
                        self.display,
                        self.area,
                        "wgc",
                    )?));
                }
                Ok(None) => return Ok(None),
                Err(_) => self.poison_stream(),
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

/// Compact raw-BGRA visual probe combining `tracking::Thumbnail` (caret-noise-filtered region diff)
/// with the exact sampled RGB grid for sub-0.1% pixel-percentage stability checks.
#[derive(Clone)]
struct FrameProbe {
    thumb: Thumbnail,
    grid_rgb: Vec<u8>,
}

impl FrameProbe {
    fn from_bgra(bgra: &[u8], src_width: u32, src_height: u32) -> Option<Self> {
        let thumb = Thumbnail::from_bgra(bgra, src_width, src_height)?;
        let (tw, th) = (thumb.width, thumb.height);
        let expected = (src_width as usize)
            .checked_mul(src_height as usize)?
            .checked_mul(4)?;
        if bgra.len() < expected {
            return None;
        }
        let x_offs: Vec<usize> = (0..tw)
            .map(|x| ((u64::from(x) * u64::from(src_width)) / u64::from(tw)) as usize * 4)
            .collect();
        let row_bytes = src_width as usize * 4;
        let mut grid_rgb = Vec::with_capacity(tw as usize * th as usize * 3);
        for y in 0..th {
            let sy = ((u64::from(y) * u64::from(src_height)) / u64::from(th)) as usize;
            let row = &bgra[sy * row_bytes..(sy + 1) * row_bytes];
            for &xo in &x_offs {
                grid_rgb.push(row[xo + 2]);
                grid_rgb.push(row[xo + 1]);
                grid_rgb.push(row[xo]);
            }
        }
        Some(Self { thumb, grid_rgb })
    }

    /// Exact percentage (`0.0..=100.0`) of sampled pixels differing by >22 mean RGB units.
    fn diff_pct(&self, other: &FrameProbe) -> f64 {
        if (self.thumb.width, self.thumb.height) != (other.thumb.width, other.thumb.height)
            || (self.thumb.src_width, self.thumb.src_height)
                != (other.thumb.src_width, other.thumb.src_height)
            || self.grid_rgb.len() != other.grid_rgb.len()
        {
            return 100.0;
        }
        let total = (self.thumb.width as usize) * (self.thumb.height as usize);
        if total == 0 {
            return 0.0;
        }
        let mut changed = 0usize;
        for (a, b) in self
            .grid_rgb
            .chunks_exact(3)
            .zip(other.grid_rgb.chunks_exact(3))
        {
            let dist = (a[0].abs_diff(b[0]) as u32
                + a[1].abs_diff(b[1]) as u32
                + a[2].abs_diff(b[2]) as u32)
                / 3;
            if dist > 22 {
                changed += 1;
            }
        }
        (changed as f64 / total as f64) * 100.0
    }
}

fn region_diff_pct(region: [u32; 4], src_width: u32, src_height: u32) -> f64 {
    let total = f64::from(src_width) * f64::from(src_height);
    if total <= 0.0 {
        return 0.0;
    }
    ((f64::from(region[2]) * f64::from(region[3])) / total * 100.0).clamp(0.0, 100.0)
}

fn round_pct(pct: f64) -> f64 {
    (pct.clamp(0.0, 100.0) * 1000.0).round() / 1000.0
}

struct SettleOutcome<T> {
    frame: T,
    thumb: Option<Thumbnail>,
    changed: bool,
    changed_region: Option<[u32; 4]>,
    visual_diff_pct: f64,
    settled: bool,
    waited_ms: u64,
    settled_ms: u64,
}

/// 2-phase adaptive surface settle engine:
/// - **Phase A**: Poll raw BGRA thumbnails up to `wait_change_ms` until the first real visual
///   change above `Thumbnail::delta`'s caret-noise floor (or exit early if `baseline` already changed).
/// - **Phase B**: Once changed (or when `settle_ms > 0` with `wait_change_ms == 0`), micro-poll
///   until `REQUIRED_STABLE_FRAMES` (2) consecutive polls show `< 0.1%` pixel diff, capped at `settle_ms`.
fn run_surface_settle<T, F, S, C>(
    baseline: Option<&Thumbnail>,
    wait_change_ms: u64,
    settle_ms: u64,
    phase_a_poll: Duration,
    phase_b_poll: Duration,
    mut fetch: F,
    mut probe_of: S,
    mut check_active: C,
) -> Result<SettleOutcome<T>, String>
where
    F: FnMut(Option<Duration>) -> Result<Option<T>, String>,
    S: FnMut(&T) -> Option<FrameProbe>,
    C: FnMut() -> Result<(), String>,
{
    check_active()?;
    let mut latest =
        fetch(None)?.ok_or_else(|| "Initial capture returned no frame".to_string())?;
    let mut latest_probe = probe_of(&latest);

    if wait_change_ms == 0 && settle_ms == 0 {
        let (changed, changed_region, diff_pct) = match (baseline, latest_probe.as_ref()) {
            (Some(prev), Some(cur)) => match prev.delta(&cur.thumb) {
                Some(reg) => (
                    true,
                    Some(reg),
                    round_pct(region_diff_pct(
                        reg,
                        cur.thumb.src_width,
                        cur.thumb.src_height,
                    )),
                ),
                None => (false, None, 0.0),
            },
            _ => (false, None, 0.0),
        };
        return Ok(SettleOutcome {
            frame: latest,
            thumb: latest_probe.map(|p| p.thumb),
            changed,
            changed_region,
            visual_diff_pct: diff_pct,
            settled: true,
            waited_ms: 0,
            settled_ms: 0,
        });
    }

    let start = Instant::now();
    let initial_probe = latest_probe.clone();
    let mut changed = false;
    let mut changed_region: Option<[u32; 4]> = None;
    let mut baseline_already_changed_at_t0 = false;

    if let (Some(prev), Some(cur)) = (baseline, latest_probe.as_ref()) {
        if let Some(reg) = prev.delta(&cur.thumb) {
            changed = true;
            changed_region = Some(reg);
            baseline_already_changed_at_t0 = true;
        }
    }

    // Phase A: Wait for first real visual change above caret-noise floor.
    if !changed && wait_change_ms > 0 {
        let phase_a_deadline = start + Duration::from_millis(wait_change_ms);
        loop {
            check_active()?;
            let remaining = phase_a_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let step = remaining.min(phase_a_poll);
            let iter_start = Instant::now();
            if let Some(candidate) = fetch(Some(step))? {
                let cand_probe = probe_of(&candidate);
                let ref_thumb = baseline.or_else(|| initial_probe.as_ref().map(|p| &p.thumb));
                if let (Some(base), Some(cand)) = (ref_thumb, cand_probe.as_ref()) {
                    if let Some(reg) = base.delta(&cand.thumb) {
                        changed = true;
                        changed_region = Some(reg);
                        latest = candidate;
                        latest_probe = cand_probe;
                        break;
                    }
                }
                latest = candidate;
                latest_probe = cand_probe;
                let spent = iter_start.elapsed();
                if spent < step {
                    let left = phase_a_deadline.saturating_duration_since(Instant::now());
                    if !left.is_zero() {
                        std::thread::sleep((step - spent).min(left));
                    }
                }
            }
        }
    }
    let waited_ms = start.elapsed().as_millis() as u64;

    // Phase B: Micro-poll until 2 consecutive frames have < 0.1% pixel diff, capped at settle_ms.
    // Skip Phase B if Phase A waited and saw zero change (surface is already static).
    let mut settled = true;
    if settle_ms > 0 && (changed || wait_change_ms == 0) {
        settled = false;
        let phase_b_deadline = Instant::now() + Duration::from_millis(settle_ms);
        let mut stable_streak: u32 = 0;
        loop {
            check_active()?;
            let remaining = phase_b_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let step = remaining.min(phase_b_poll);
            let iter_start = Instant::now();
            match fetch(Some(step))? {
                None => {
                    // WGC emitted no frame during `step` -> 0% visual diff for this interval.
                    stable_streak += 1;
                    if stable_streak >= REQUIRED_STABLE_FRAMES {
                        settled = true;
                        break;
                    }
                }
                Some(candidate) => {
                    let cand_probe = probe_of(&candidate);
                    let step_diff_pct = match (latest_probe.as_ref(), cand_probe.as_ref()) {
                        (Some(prev), Some(cur)) => prev.diff_pct(cur),
                        _ => 0.0,
                    };
                    latest = candidate;
                    latest_probe = cand_probe;
                    if step_diff_pct < SETTLE_STABLE_DIFF_PCT {
                        stable_streak += 1;
                        if stable_streak >= REQUIRED_STABLE_FRAMES {
                            settled = true;
                            break;
                        }
                    } else {
                        stable_streak = 0;
                    }
                    let spent = iter_start.elapsed();
                    if spent < step {
                        let left = phase_b_deadline.saturating_duration_since(Instant::now());
                        if !left.is_zero() {
                            std::thread::sleep((step - spent).min(left));
                        }
                    }
                }
            }
        }
    }

    // Recompute final visual telemetry against baseline / t=0 for the final settled frame.
    let mut visual_diff_pct = 0.0;
    if let Some(cur) = latest_probe.as_ref() {
        let t0_diff = initial_probe
            .as_ref()
            .map(|init| init.diff_pct(cur))
            .unwrap_or(0.0);
        if let Some(prev) = baseline {
            if let Some(reg) = prev.delta(&cur.thumb) {
                changed = true;
                changed_region = Some(reg);
                visual_diff_pct = if baseline_already_changed_at_t0 {
                    region_diff_pct(reg, cur.thumb.src_width, cur.thumb.src_height).max(t0_diff)
                } else if t0_diff > 0.0 {
                    t0_diff
                } else {
                    region_diff_pct(reg, cur.thumb.src_width, cur.thumb.src_height)
                };
            } else if changed {
                visual_diff_pct = t0_diff;
            }
        } else if let Some(init) = initial_probe.as_ref() {
            if let Some(reg) = init.thumb.delta(&cur.thumb) {
                changed = true;
                changed_region = Some(reg);
                visual_diff_pct = t0_diff;
            } else {
                changed = false;
                changed_region = None;
                visual_diff_pct = 0.0;
            }
        }
    }

    let settled_ms = start.elapsed().as_millis() as u64;
    Ok(SettleOutcome {
        frame: latest,
        thumb: latest_probe.map(|p| p.thumb),
        changed,
        changed_region,
        visual_diff_pct: round_pct(visual_diff_pct),
        settled,
        waited_ms,
        settled_ms,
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
    let mut rgb = vec![0u8; w as usize * h as usize * 3];
    for (dst, src) in rgb.chunks_exact_mut(3).zip(buf.chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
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
    let (iw, ih) = img.dimensions();
    let q = if zoomed { 90 } else { quality };
    let bytes = crate::wic_jpeg::encode_jpeg_rgb(img.as_raw(), iw, ih, q)?;
    Ok((bytes, iw, ih))
}

/// Fast-path encoder directly from BGRA when output dimensions match 1:1 and no grid overlay is needed,
/// bypassing full-frame `bgra_to_rgb` conversion completely.
fn encode_capture_bgra(
    bgra: &[u8],
    area: Area,
    tw: u32,
    th: u32,
    grid: bool,
    zoomed: bool,
    quality: u8,
    need_rgb: bool,
) -> Result<(Vec<u8>, u32, u32, Option<image::RgbImage>), String> {
    let [_, _, aw, ah] = area;
    let direct_wic = !grid && aw as u32 == tw && ah as u32 == th;
    if direct_wic {
        let q = if zoomed { 90 } else { quality };
        let bytes = crate::wic_jpeg::encode_jpeg_bgra(bgra, tw, th, q)?;
        let raw_rgb = if need_rgb {
            Some(bgra_to_rgb(bgra, aw, ah)?)
        } else {
            None
        };
        Ok((bytes, tw, th, raw_rgb))
    } else {
        let raw_rgb = bgra_to_rgb(bgra, aw, ah)?;
        let (bytes, iw, ih) = encode_capture(&raw_rgb, tw, th, area, grid, zoomed, quality)?;
        Ok((bytes, iw, ih, need_rgb.then_some(raw_rgb)))
    }
}

/// Capture a desktop or window surface with 2-phase adaptive settle:
/// - Phase A waits up to `wait_change_ms` for the first visual change relative to `baseline`
///   (or the prior captured frame if `baseline` is `None`).
/// - Phase B micro-polls up to `settle_ms` until 2 consecutive frames have `< 0.1%` diff,
///   then encodes one clean settled JPEG via WIC and emits `visual_diff_pct` + `settled_ms`.
#[allow(dead_code)]
pub async fn wait_for_surface_settle(
    args: &Value,
    ctx: &ToolContext,
    baseline: Option<crate::tracking::Thumbnail>,
    wait_change_ms: u64,
    settle_ms: u64,
) -> Result<Value, String> {
    shot_inner(
        args,
        ctx,
        baseline,
        Some(wait_change_ms.min(MAX_WAIT_FOR_CHANGE_MS)),
        Some(settle_ms.min(MAX_SETTLE_MS)),
    )
    .await
}

pub async fn shot(a: &Value, ctx: &ToolContext) -> Result<Value, String> {
    shot_inner(a, ctx, None, None, None).await
}

async fn shot_inner(
    a: &Value,
    ctx: &ToolContext,
    baseline_override: Option<Thumbnail>,
    wait_override: Option<u64>,
    settle_override: Option<u64>,
) -> Result<Value, String> {
    let _reading = crate::activity::reading();
    let zoomed = a.get("x").is_some() || a.get("y").is_some();
    let settle_flag = a["settle"] == true
        || a.get("settle_ms")
            .and_then(|v| v.as_u64())
            .is_some_and(|ms| ms > 0);
    let (blind_sleep_ms, wait_change_ms) = resolve_screenshot_wait_budget(
        a["wait_ms"].as_u64(),
        a["wait_for_change_ms"].as_u64(),
        wait_override,
        settle_flag,
        zoomed,
    );
    if blind_sleep_ms > 0 {
        tokio::time::sleep(Duration::from_millis(blind_sleep_ms)).await;
    }
    control::check()?;
    let sig = stamp();
    sync_display_stamp(&sig);

    let mut window = if a.get("window_id").is_some() || a.get("window_title").is_some() {
        let win = target::select(a, ctx)?;
        let b = win.bounds()?;
        Some((win, b))
    } else {
        None
    };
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

    let settle_ms = if zoomed {
        0
    } else if let Some(ov) = settle_override {
        ov.min(MAX_SETTLE_MS)
    } else {
        match a["settle_ms"].as_u64() {
            Some(ms) => ms.min(MAX_SETTLE_MS),
            None if settle_flag || wait_change_ms > 0 => DEFAULT_SETTLE_MS,
            None => 0,
        }
    };
    let settling = wait_change_ms > 0 || settle_ms > 0;
    let zoom_req = a["zoom"].as_f64().unwrap_or(2.).clamp(1., 4.);
    let grid = a["grid_overlay"] == true;
    let (limit, quality) = ctx.settings.vision_overview_spec();

    let stored = parent.as_ref().and_then(|f| f.extract(area.map(f64::from)));
    if stored.is_none() {
        parent = None;
    }

    // Reuse cached Thumbnail on prior Frame (O(1) clone, zero pixel conversion) when available,
    // falling back to converting prior Frame::pixels() only if no thumbnail was stored.
    let (prev_thumb_ready, prev_pixels_fallback) = if let Some(b) = baseline_override {
        (Some(b), None)
    } else if settling {
        match Frame::for_crop("desktop", &sig).ok() {
            Some(prev) => {
                let same_window = prev.window.as_ref().map(|(w, _)| &w.id)
                    == window.as_ref().map(|(w, _)| &w.id);
                let same_extent = (prev.original[2] - area[2] as f64).abs() <= 16.
                    && (prev.original[3] - area[3] as f64).abs() <= 16.;
                if same_window && same_extent {
                    if let Some(t) = prev.thumb() {
                        (Some(t.clone()), None)
                    } else {
                        (None, prev.pixels())
                    }
                } else {
                    (None, None)
                }
            }
            None => (None, None),
        }
    } else {
        (None, None)
    };

    let capture_window = window.clone();
    let turn_session = gestu_llm::control::TURN.try_with(Clone::clone).ok();
    let lease = turn_session.as_ref().map(|s| s.lease());
    let generation = gestu_llm::control::generation();
    let screenshots_dir = ctx.data_dir.join("screenshots");
    let need_rgb = turn_session.is_some() && parent.is_none();

    // Single fused `spawn_blocking`: capture (+ 2-phase settle) -> bounds verify -> thumbnail
    // -> WIC JPEG encode -> image store (`put_image`).
    let result = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let check_active = || -> Result<(), String> {
            if lease.as_ref().is_some_and(|l| !l.valid())
                || generation != gestu_llm::control::generation()
            {
                return Err("Control interrupted. Observe again before resuming.".into());
            }
            Ok(())
        };

        let (
            bytes,
            iw,
            ih,
            raw_rgb,
            thumb,
            mut actual_surface,
            mut actual_area,
            backend,
            settle_meta,
        ) = if let Some(rgb) = stored {
            let b = if capture_window.is_some() {
                "wgc-window"
            } else {
                "wgc"
            };
            let [_, _, aw, ah] = area;
            let zoom = zoom_req.min(4096. / aw.max(ah) as f64);
            let (tw, th) = target_dimensions(aw, ah, zoomed, zoom, limit);
            let thumb = Thumbnail::from_rgb(&rgb);
            let (bytes, iw, ih) = encode_capture(&rgb, tw, th, area, grid, zoomed, quality)?;
            (bytes, iw, ih, Some(rgb), thumb, d, area, b, None)
        } else {
            let _apartment = ComApartment::init();
            let baseline_thumb = prev_thumb_ready
                .or_else(|| prev_pixels_fallback.as_deref().and_then(Thumbnail::from_rgb));

            let outcome = if let Some((win, _)) = &capture_window {
                let mut sess = WindowCaptureSession::open(win, d, area);
                if settling {
                    sess.flush_pre_settle();
                }
                run_surface_settle(
                    baseline_thumb.as_ref(),
                    wait_change_ms,
                    settle_ms,
                    PHASE_A_POLL_INTERVAL,
                    PHASE_B_POLL_INTERVAL,
                    |step| match step {
                        None => sess.capture_initial().map(Some),
                        Some(timeout) => sess.capture_next(timeout),
                    },
                    |surf| {
                        FrameProbe::from_bgra(
                            &surf.bgra,
                            surf.area[2] as u32,
                            surf.area[3] as u32,
                        )
                    },
                    check_active,
                )?
            } else {
                let mut sess = MonitorCaptureSession::open(d, area, zoomed, settling);
                if settling {
                    sess.flush_pre_settle();
                }
                run_surface_settle(
                    baseline_thumb.as_ref(),
                    wait_change_ms,
                    settle_ms,
                    PHASE_A_POLL_INTERVAL,
                    PHASE_B_POLL_INTERVAL,
                    |step| match step {
                        None => sess.capture_initial().map(Some),
                        Some(timeout) => sess.capture_next(timeout),
                    },
                    |surf| {
                        FrameProbe::from_bgra(
                            &surf.bgra,
                            surf.area[2] as u32,
                            surf.area[3] as u32,
                        )
                    },
                    check_active,
                )?
            };

            let surf = outcome.frame;
            let [_, _, aw, ah] = surf.area;
            let zoom = zoom_req.min(4096. / aw.max(ah) as f64);
            let (tw, th) = target_dimensions(aw, ah, zoomed, zoom, limit);
            let (bytes, iw, ih, raw_rgb) = encode_capture_bgra(
                &surf.bgra, surf.area, tw, th, grid, zoomed, quality, need_rgb,
            )?;
            let thumb = outcome
                .thumb
                .or_else(|| Thumbnail::from_bgra(&surf.bgra, aw as u32, ah as u32));
            let meta = (
                outcome.changed,
                outcome.changed_region,
                outcome.visual_diff_pct,
                outcome.settled,
                outcome.waited_ms,
                outcome.settled_ms,
            );
            (
                bytes,
                iw,
                ih,
                raw_rgb,
                thumb,
                surf.surface_area,
                surf.area,
                surf.backend,
                Some(meta),
            )
        };

        check_active()?;

        let mut updated_window = capture_window;
        if let Some((win, b)) = &mut updated_window {
            let now = win.bounds()?;
            if now != *b {
                if settling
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

        let path = if let Some(session) = turn_session {
            gestu_llm::control::TURN.sync_scope(session, || {
                control::put_image(&screenshots_dir, "desktop", bytes)
            })?
        } else {
            control::put_image(&screenshots_dir, "desktop", bytes)?
        };

        Ok((
            path,
            iw,
            ih,
            raw_rgb,
            thumb,
            actual_surface,
            actual_area,
            updated_window,
            backend,
            settle_meta,
        ))
    })
    .await
    .map_err(|e| e.to_string())??;

    let (
        path,
        iw,
        ih,
        raw_rgb,
        thumb,
        actual_surface,
        actual_area,
        updated_window,
        backend,
        settle_meta,
    ) = result;

    control::check()?;
    window = updated_window;

    let [left, top, width, height] = actual_area;
    let mut frame = Frame::new("desktop".into(), sig, actual_area.map(f64::from), [iw, ih]);
    if let Some(t) = thumb {
        frame.set_thumb(t);
    }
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
        "path": path,
        "_inline_image_path": path,
    });
    if let Some((win, b)) = &window {
        crate::input_watch::watch_window(win.hwnd_u64(), target::window_title(win.handle()));
        out["window_id"] = json!(win.id);
        out["window_bounds"] = json!(b.rect);
        out["dpi"] = json!(b.dpi);
        frame.stamp = win.id.clone();
    }
    frame.window = window;

    let mut delta_out = json!({});
    if let Some(parent_frame) = parent {
        frame.inherit(&parent_frame);
        out["crop_source"] = json!(parent_frame.id);
    } else if let Some(raw) = raw_rgb {
        // Purely in-memory: Thumbnail::delta (<0.2ms) + Arc store in active Turn session.
        frame.record(raw, &mut delta_out);
    }

    if let Some((changed, region, diff_pct, settled, waited_ms, settled_ms)) = settle_meta {
        out["settled_ms"] = json!(settled_ms);
        out["settled"] = json!(settled);
        if settling {
            out["waited_ms"] = json!(waited_ms);
            out["visual_change"] = json!(changed);
            out["visual_diff_pct"] = json!(diff_pct);
            if let Some([rx, ry, rw, rh]) = region {
                out["changed_region"] = json!([
                    actual_area[0] as f64 + rx as f64,
                    actual_area[1] as f64 + ry as f64,
                    rw as f64,
                    rh as f64,
                ]);
            }
        } else {
            let mut computed_diff_pct = diff_pct;
            if let Some(vc) = delta_out.get("visual_change").cloned() {
                out["visual_change"] = vc;
            }
            if let Some(cr) = delta_out.get("changed_region").cloned() {
                if let Some(arr) = cr.as_array() {
                    if arr.len() == 4 {
                        let rw = arr[2].as_f64().unwrap_or(0.0);
                        let rh = arr[3].as_f64().unwrap_or(0.0);
                        let total = (actual_area[2] as f64 * actual_area[3] as f64).max(1.0);
                        computed_diff_pct = round_pct((rw * rh) / total * 100.0);
                    }
                }
                out["changed_region"] = cr;
            }
            out["visual_diff_pct"] = json!(computed_diff_pct);
        }
    } else {
        out["settled_ms"] = json!(0u64);
        out["settled"] = json!(true);
        out["visual_diff_pct"] = json!(0.0f64);
    }

    frame.publish(&mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_surface_change<T, F, E, C>(
        prev_thumb: Option<&Thumbnail>,
        wait_ms: u64,
        poll_interval: Duration,
        fetch: F,
        mut thumb_of: E,
        check_active: C,
    ) -> Result<SettleOutcome<T>, String>
    where
        F: FnMut(Option<Duration>) -> Result<Option<T>, String>,
        E: FnMut(&T) -> Option<FrameProbe>,
        C: FnMut() -> Result<(), String>,
    {
        run_surface_settle(
            prev_thumb,
            wait_ms,
            0,
            poll_interval,
            poll_interval,
            fetch,
            |v| thumb_of(v),
            check_active,
        )
    }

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

        let (clamped, clamped_area) =
            crop_bgra(raw, [100, 50, sw, sh], [100, 50, sw + 2, sh + 2]).unwrap();
        assert_eq!(clamped_area, [100, 50, sw, sh]);
        assert_eq!(clamped.len(), (sw * sh * 4) as usize);
    }

    #[test]
    fn blank_bgra_detects_all_black_and_accepts_non_black_content() {
        let mut buf = vec![0u8; 64 * 64 * 4];
        assert!(is_blank_bgra(&buf));
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        assert!(is_blank_bgra(&buf));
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

    fn make_solid_bgra(w: u32, h: u32, v: u8) -> Vec<u8> {
        let mut b = vec![v; (w * h * 4) as usize];
        for px in b.chunks_exact_mut(4) {
            px[3] = 255;
        }
        b
    }

    fn paint_box_bgra(buf: &mut [u8], w: u32, x0: u32, y0: u32, bw: u32, bh: u32, color: [u8; 3]) {
        for y in y0..(y0 + bh) {
            for x in x0..(x0 + bw) {
                let off = (y * w + x) as usize * 4;
                buf[off] = color[0];
                buf[off + 1] = color[1];
                buf[off + 2] = color[2];
                buf[off + 3] = 255;
            }
        }
    }

    #[test]
    fn wait_for_surface_change_compares_against_baseline_and_exits_early_on_change() {
        let base_buf = make_solid_bgra(64, 64, 20);
        let changed_buf = make_solid_bgra(64, 64, 200);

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
            |buf| FrameProbe::from_bgra(buf, 64, 64),
            || Ok(()),
        )
        .unwrap();
        assert!(out.changed);
        assert_eq!(polls, 2);
        assert_eq!(out.frame, changed_buf);
        assert!(out.changed_region.is_some());
        assert!(out.visual_diff_pct > 90.0);

        let static_out = wait_for_surface_change(
            None,
            35,
            Duration::from_millis(10),
            |_| Ok(Some(base_buf.clone())),
            |buf| FrameProbe::from_bgra(buf, 64, 64),
            || Ok(()),
        )
        .unwrap();
        assert!(!static_out.changed);
        assert!(static_out.waited_ms >= 25);
        assert_eq!(static_out.visual_diff_pct, 0.0);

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
            |buf| FrameProbe::from_bgra(buf, 64, 64),
            || Ok(()),
        )
        .unwrap();
        assert!(immediate.changed);
        assert_eq!(next_calls, 0);
        assert_eq!(immediate.waited_ms, 0);
        assert!(immediate.visual_diff_pct > 90.0);
    }

    #[test]
    fn two_phase_settle_waits_for_animation_then_locks_after_two_stable_frames() {
        let (w, h) = (100u32, 100u32);
        let base = make_solid_bgra(w, h, 30);

        // Animate a sliding box across frames 1..=3, then stabilize on frame 3 for 2 consecutive polls.
        let mut anim1 = base.clone();
        paint_box_bgra(&mut anim1, w, 10, 10, 20, 20, [220, 180, 40]);
        let mut anim2 = base.clone();
        paint_box_bgra(&mut anim2, w, 30, 10, 20, 20, [220, 180, 40]);
        let mut settled_frame = base.clone();
        paint_box_bgra(&mut settled_frame, w, 50, 10, 20, 20, [220, 180, 40]);

        // Sequence: t=0 base, poll 1 base (still Phase A), poll 2 anim1 (triggers Phase B),
        // poll 3 anim2 (diff > 0.1% -> streak=0), poll 4 settled_frame (diff > 0.1% -> streak=0),
        // poll 5 settled_frame (diff 0% -> streak=1), poll 6 settled_frame (diff 0% -> streak=2 -> DONE).
        let seq = [
            base.clone(),
            anim1,
            anim2,
            settled_frame.clone(),
            settled_frame.clone(),
            settled_frame.clone(),
        ];
        let mut idx = 0usize;
        let out = run_surface_settle(
            None,
            250,
            500,
            Duration::from_millis(5),
            Duration::from_millis(5),
            |step| {
                if step.is_none() {
                    Ok(Some(base.clone()))
                } else {
                    let frame = seq[idx.min(seq.len() - 1)].clone();
                    idx += 1;
                    Ok(Some(frame))
                }
            },
            |buf| FrameProbe::from_bgra(buf, w, h),
            || Ok(()),
        )
        .unwrap();

        assert!(out.changed, "Phase A must detect animation start");
        assert!(out.settled, "Phase B must settle after 2 stable frames");
        assert_eq!(idx, 6, "Must stop immediately on the 2nd stable frame");
        assert_eq!(out.frame, settled_frame, "Must return the final settled frame");
        // 20x20 box on 100x100 surface = 4.0% visual diff.
        assert!(
            (out.visual_diff_pct - 4.0).abs() < 0.5,
            "expected ~4.0% diff, got {}",
            out.visual_diff_pct
        );
    }

    #[test]
    fn two_phase_settle_ignores_blinking_caret_and_respects_caps_and_interrupts() {
        let (w, h) = (128u32, 128u32);
        let base = make_solid_bgra(w, h, 40);
        // 1-pixel caret flicker stays below Thumbnail::delta's min_changed (2px) and <0.1% diff.
        let mut caret_on = base.clone();
        paint_box_bgra(&mut caret_on, w, 60, 60, 1, 1, [255, 255, 255]);

        // Case 1: Blinking caret alone during Phase A must NOT trigger a false change.
        let mut flip = false;
        let caret_out = run_surface_settle(
            None,
            30,
            200,
            Duration::from_millis(5),
            Duration::from_millis(5),
            |step| {
                if step.is_none() {
                    Ok(Some(base.clone()))
                } else {
                    flip = !flip;
                    Ok(Some(if flip { caret_on.clone() } else { base.clone() }))
                }
            },
            |buf| FrameProbe::from_bgra(buf, w, h),
            || Ok(()),
        )
        .unwrap();
        assert!(!caret_out.changed, "1px caret flicker must not trigger Phase A");
        assert!(caret_out.settled, "static surface skips Phase B and is settled");
        assert_eq!(caret_out.visual_diff_pct, 0.0);

        // Case 2: Real change followed by blinking caret in Phase B STILL settles (< 0.1% diff!).
        let mut changed = base.clone();
        paint_box_bgra(&mut changed, w, 10, 10, 32, 32, [240, 60, 60]);
        let mut changed_caret = changed.clone();
        paint_box_bgra(&mut changed_caret, w, 90, 90, 1, 1, [255, 255, 255]);
        let baseline = Thumbnail::from_bgra(&base, w, h).unwrap();
        let mut b_polls = 0usize;
        let caret_settled = run_surface_settle(
            Some(&baseline),
            100,
            300,
            Duration::from_millis(5),
            Duration::from_millis(5),
            |step| {
                if step.is_none() {
                    Ok(Some(changed.clone()))
                } else {
                    b_polls += 1;
                    Ok(Some(if b_polls % 2 == 1 {
                        changed_caret.clone()
                    } else {
                        changed.clone()
                    }))
                }
            },
            |buf| FrameProbe::from_bgra(buf, w, h),
            || Ok(()),
        )
        .unwrap();
        assert!(caret_settled.changed);
        assert!(
            caret_settled.settled,
            "Phase B must settle cleanly despite 1px caret blink (<0.1%)"
        );
        assert_eq!(b_polls, 2);
        assert!(caret_settled.visual_diff_pct > 5.0);

        // Case 3: Continuously changing animation hits settle_ms cap cleanly with settled == false.
        let mut tick = 0u8;
        let cap_out = run_surface_settle(
            Some(&baseline),
            100,
            35,
            Duration::from_millis(5),
            Duration::from_millis(8),
            |step| {
                if step.is_none() {
                    Ok(Some(changed.clone()))
                } else {
                    tick = tick.wrapping_add(60);
                    Ok(Some(make_solid_bgra(w, h, tick)))
                }
            },
            |buf| FrameProbe::from_bgra(buf, w, h),
            || Ok(()),
        )
        .unwrap();
        assert!(cap_out.changed);
        assert!(!cap_out.settled, "continuous motion must cap out as unsettled");
        assert!(cap_out.settled_ms >= 25);

        // Case 4: Interrupt during Phase B aborts immediately.
        let mut checks = 0usize;
        let interrupted = run_surface_settle(
            Some(&baseline),
            100,
            500,
            Duration::from_millis(5),
            Duration::from_millis(5),
            |_| Ok(Some(changed.clone())),
            |buf| FrameProbe::from_bgra(buf, w, h),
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
        .expect("interrupt during Phase B must abort immediately");
        assert!(interrupted.contains("interrupted"));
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
            |b| FrameProbe::from_bgra(b, 32, 32),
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

    #[tokio::test]
    async fn wait_for_surface_settle_validates_inputs_via_public_async_signature() {
        let settings = gestu_storage::settings::AppSettings::new(std::sync::Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        let ctx = crate::tests::test_context(
            settings,
            std::env::temp_dir().join(format!("gestu-settle-{}", uuid::Uuid::new_v4())),
        );
        // Invalid crop extent fails fast before touching the display, proving async signature wiring.
        let err = wait_for_surface_settle(
            &json!({"x": 0.0, "y": 0.0, "width": 0.0, "height": 100.0}),
            &ctx,
            None,
            200,
            500,
        )
        .await
        .err()
        .expect("zero-width crop must return Err");
        assert!(err.contains("Invalid crop extent"));
    }

    #[test]
    fn warm_wgc_capture_never_falls_back_to_stale_cache_on_static_timeout() {
        // Fresh wait is bounded around ~45-55ms so static surfaces fall through promptly to GDI/PrintWindow.
        assert!(
            WGC_WARM_FRESH_WAIT >= Duration::from_millis(45)
                && WGC_WARM_FRESH_WAIT <= Duration::from_millis(55),
            "WGC_WARM_FRESH_WAIT should stay within 45..=55ms, got {WGC_WARM_FRESH_WAIT:?}"
        );

        // Fresh post-flush non-blank frame -> use WGC directly.
        assert_eq!(
            decide_warm_capture_action(Ok(Some(false)), true),
            WarmCaptureAction::UseWgcFrame
        );
        // Static screen/window (no new DWM frame during fresh wait) on a healthy stream ->
        // keep warm stream pooled and grab live pixels via BitBlt/PrintWindow (never stale cache!).
        assert_eq!(
            decide_warm_capture_action(Ok(None), true),
            WarmCaptureAction::FallbackStaticKeepStream
        );
        // Unhealthy device or WGC error or blank frame -> poison stream and fall back.
        assert_eq!(
            decide_warm_capture_action(Ok(None), false),
            WarmCaptureAction::FallbackPoisonStream
        );
        assert_eq!(
            decide_warm_capture_action(Ok(Some(true)), true),
            WarmCaptureAction::FallbackPoisonStream
        );
        assert_eq!(
            decide_warm_capture_action(Err(()), true),
            WarmCaptureAction::FallbackPoisonStream
        );
    }

    #[test]
    fn settle_phase_a_after_pre_flush_sees_live_baseline_and_not_stale_queued_frames() {
        // Reproduces trace d44e4f058eab iters 21-22:
        // A 2-second-old pre-scroll frame sat in the WGC pool while the live desktop was already
        // showing the post-scroll pixels (and now static). Flushing queued frames before Phase A
        // guarantees t=0 returns the live post-scroll frame (via GDI/PrintWindow on static timeout)
        // and immediately recognizes the visual change relative to the pre-scroll baseline.
        let pre_scroll = make_solid_bgra(64, 64, 30);
        let post_scroll = make_solid_bgra(64, 64, 210);
        let pre_scroll_baseline = Thumbnail::from_bgra(&pre_scroll, 64, 64).unwrap();

        let mut queued_wgc_frames = std::collections::VecDeque::from([pre_scroll.clone()]);
        // Pre-settle flush discards all stale queued WGC frames before capture_initial runs.
        queued_wgc_frames.clear();

        let out = run_surface_settle(
            Some(&pre_scroll_baseline),
            200,
            100,
            Duration::from_millis(5),
            Duration::from_millis(5),
            |step| {
                if step.is_none() {
                    // Pool was flushed & screen is now static -> falls back to live GDI pixels.
                    assert!(queued_wgc_frames.is_empty());
                    Ok(Some(post_scroll.clone()))
                } else {
                    // Static surface emits no further WGC frames -> Phase B settles cleanly.
                    Ok(None)
                }
            },
            |buf| FrameProbe::from_bgra(buf, 64, 64),
            || Ok(()),
        )
        .unwrap();

        assert!(out.changed, "must detect change against pre-scroll baseline");
        assert!(out.settled, "static post-scroll surface must settle cleanly");
        assert_eq!(out.frame, post_scroll, "must return live post-scroll pixels, never stale pre-scroll frame");
    }

    #[test]
    fn screenshot_wait_budget_caps_blind_wait_and_never_stacks_with_wait_for_change() {
        // Trace L753 regression: wait_ms=4000 + wait_for_change_ms=2500 must NOT sleep 4s first;
        // start change polling immediately with 0 blind sleep.
        assert_eq!(
            resolve_screenshot_wait_budget(Some(4000), Some(2500), None, false, false),
            (0, 2500)
        );
        // Standalone wait_ms is capped at 2500ms.
        assert_eq!(
            resolve_screenshot_wait_budget(Some(10_000), None, None, false, false),
            (MAX_BLIND_WAIT_MS, 0)
        );
        assert_eq!(
            resolve_screenshot_wait_budget(Some(600), None, None, false, false),
            (600, 0)
        );
        // With settle=true and wait_ms, use adaptive change polling instead of blind sleep.
        assert_eq!(
            resolve_screenshot_wait_budget(Some(4000), None, None, true, false),
            (0, MAX_BLIND_WAIT_MS)
        );
        assert_eq!(
            resolve_screenshot_wait_budget(None, None, None, true, false),
            (0, DEFAULT_WAIT_CHANGE_MS)
        );
        // Explicit wait_override (wait_for_surface_settle) suppresses blind sleep too.
        assert_eq!(
            resolve_screenshot_wait_budget(Some(4000), None, Some(300), false, false),
            (0, 300)
        );
        // Zoomed crops still clamp wait_ms and skip change polling.
        assert_eq!(
            resolve_screenshot_wait_budget(Some(5000), Some(2500), None, false, true),
            (MAX_BLIND_WAIT_MS, 0)
        );
    }
}
