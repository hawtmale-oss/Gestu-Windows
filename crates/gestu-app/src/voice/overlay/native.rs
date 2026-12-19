//! Win32 layered windows. The edge strips have no input surface. DIBs are
//! composed offscreen and submitted atomically, never cleared between frames.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use std::cell::Cell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, w},
};

#[link(name = "Wtsapi32")]
unsafe extern "system" {
    fn WTSRegisterSessionNotification(window: HWND, flags: u32) -> BOOL;
    fn WTSUnRegisterSessionNotification(window: HWND) -> BOOL;
}

thread_local! {
    static LOCKED:Cell<bool>=const{Cell::new(false)};
    static DRAG:Cell<Option<(i32,i32)>>=const{Cell::new(None)};
    static MOVED:Cell<bool>=const{Cell::new(false)};
    static FOLD:Cell<bool>=const{Cell::new(false)};
    static WHEEL:Cell<i32>=const{Cell::new(0)};
    static DISPLAY:Cell<bool>=const{Cell::new(false)};
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let mut cursor = POINT::default();
            let mut r = RECT::default();
            if GetCursorPos(&mut cursor).is_ok() && GetWindowRect(hwnd, &mut r).is_ok() {
                DRAG.set(Some((cursor.x - r.left, cursor.y - r.top)));
                SetCapture(hwnd);
            }
        }
        WM_MOUSEMOVE => {
            if let Some((x, y)) = DRAG.get() {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        pt.x - x,
                        pt.y - y,
                        0,
                        0,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
                    );
                }
            }
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            if DRAG.take().is_some() {
                MOVED.set(true);
                let _ = ReleaseCapture();
            }
        }
        WM_LBUTTONDBLCLK | WM_RBUTTONUP => FOLD.set(true),
        WM_MOUSEWHEEL => WHEEL.set(WHEEL.get() + ((w.0 >> 16) as i16 as i32).signum() * 5),
        WM_DISPLAYCHANGE | WM_DPICHANGED => DISPLAY.set(true),
        WM_WTSSESSION_CHANGE => {
            if w.0 == WTS_SESSION_LOCK as usize
                || w.0 == WTS_CONSOLE_DISCONNECT as usize
                || w.0 == WTS_REMOTE_DISCONNECT as usize
            {
                LOCKED.set(true);
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else if w.0 == WTS_SESSION_UNLOCK as usize
                || w.0 == WTS_CONSOLE_CONNECT as usize
                || w.0 == WTS_REMOTE_CONNECT as usize
            {
                LOCKED.set(false);
                DISPLAY.set(true);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    LRESULT(0)
}
struct Layer(HWND);
impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}
impl Layer {
    unsafe fn new(edge: bool) -> windows::core::Result<Self> {
        let mut opts = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        if edge {
            opts |= WS_EX_TRANSPARENT;
        }
        let hwnd = CreateWindowExW(
            opts,
            w!("GestuVoiceSurface"),
            if edge {
                w!("Gestu glow")
            } else {
                w!("Gestu voice ticker")
            },
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )?;
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        Ok(Self(hwnd))
    }
    unsafe fn hide(&self) {
        let _ = ShowWindow(self.0, SW_HIDE);
    }
    unsafe fn present(&self, canvas: &Canvas, x: i32, y: i32, opacity: u8) {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let origin = POINT::default();
        if UpdateLayeredWindow(
            self.0,
            None,
            Some(&POINT { x, y }),
            Some(&SIZE {
                cx: canvas.w,
                cy: canvas.h,
            }),
            Some(canvas.dc),
            Some(&origin),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
        .is_ok()
            && !IsWindowVisible(self.0).as_bool()
        {
            let _ = SetWindowPos(
                self.0,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE,
            );
        }
    }
}
struct Canvas {
    dc: HDC,
    bm: HBITMAP,
    old: HGDIOBJ,
    ptr: *mut u32,
    w: i32,
    h: i32,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bm.into());
            let _ = DeleteDC(self.dc);
        }
    }
}
impl Canvas {
    unsafe fn new(w: i32, h: i32) -> Option<Self> {
        if w <= 0 || h <= 0 || (w as i64 * h as i64) > 8_000_000 {
            return None;
        }
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return None;
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut data = std::ptr::null_mut();
        let Ok(bm) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut data, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bm.into());
        Some(Self {
            dc,
            bm,
            old,
            ptr: data.cast(),
            w,
            h,
        })
    }
    unsafe fn pixels(&mut self) -> &mut [u32] {
        std::slice::from_raw_parts_mut(self.ptr, (self.w * self.h) as usize)
    }
    unsafe fn label(&self, text: &str, mut r: RECT, size: i32, bold: bool, rgb: u32) {
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            if bold { 620 } else { 450 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old = SelectObject(self.dc, font.into());
        SetBkMode(self.dc, TRANSPARENT);
        SetTextColor(self.dc, COLORREF(rgb.swap_bytes() >> 8));
        let mut s = text.encode_utf16().collect::<Vec<_>>();
        DrawTextW(
            self.dc,
            &mut s,
            &mut r,
            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SelectObject(self.dc, old);
        let _ = DeleteObject(font.into());
    }
}
unsafe fn monitor(pt: POINT) -> MONITORINFO {
    let h = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut m = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = GetMonitorInfoW(h, &mut m);
    m
}
fn fit(v: i32, lo: i32, hi: i32) -> i32 {
    v.clamp(lo, hi.max(lo))
}
unsafe fn paint_ticker(layer: &Layer, v: &View) {
    let dpi = GetDpiForWindow(layer.0).clamp(96, 384) as i32;
    let scale = |n: i32| (n * dpi + 48) / 96;
    let primary = monitor(POINT { x: 0, y: 0 }).rcWork;
    let (x, y) = v
        .pos
        .unwrap_or((primary.left + scale(14), primary.top + scale(14)));
    let area = monitor(POINT { x, y }).rcWork;
    let size = scale(v.size);
    let head = size + scale(17);
    let row = size + scale(5);
    let pad = scale(12);
    let w = scale(if v.compact { v.width.min(240) } else { v.width }).min(area.right - area.left);
    let h = head
        + if v.items.is_empty() {
            0
        } else {
            scale(7) + (row * 2 + scale(5)) * v.items.len() as i32
        };
    let Some(mut buf) = Canvas::new(w, h) else {
        return;
    };
    let tint = match v.activity {
        Some(Activity::Input) => 0xffb361,
        Some(Activity::Reading) => 0x65efba,
        None => 0x8fd4ff,
    };
    buf.pixels().fill(0x111823);
    let rect = |left, top, right, bottom| RECT {
        left,
        top,
        right,
        bottom,
    };
    buf.label("●", rect(pad, 0, pad + size, head), size - 1, true, tint);
    buf.label(
        &format!("Gestu  ·  {}", v.status),
        rect(pad + size + scale(5), 0, w - 2 * pad, head),
        size,
        true,
        0xf0f6ff,
    );
    buf.label(
        if v.compact { "+" } else { "−" },
        rect(w - 2 * pad, 0, w, head),
        size + scale(2),
        true,
        0x98adc6,
    );
    for (i, (q, a)) in v.items.iter().enumerate() {
        let top = head + scale(3) + i as i32 * (row * 2 + scale(5));
        for (offset, who, words, color) in [(0, "You", q, 0xa7b6ce), (row, "Gestu", a, tint)] {
            let yy = top + offset;
            buf.label(
                who,
                rect(pad, yy, pad + size * 3, yy + row),
                size - 1,
                true,
                color,
            );
            buf.label(
                words,
                rect(pad + size * 3, yy, w - pad, yy + row),
                size,
                false,
                if offset == 0 { 0xbccade } else { 0xf4f7ff },
            );
        }
    }
    let _ = GdiFlush();
    let radius = scale(11);
    for (i, p) in buf.pixels().iter_mut().enumerate() {
        let (px, py) = (i as i32 % w, i as i32 / w);
        let dx = (radius - px.min(w - 1 - px)).max(0);
        let dy = (radius - py.min(h - 1 - py)).max(0);
        let d = dx * dx + dy * dy;
        if d > radius * radius {
            *p = 0;
            continue;
        }
        if d > (radius - 1) * (radius - 1) || py == head - 1 && h > head {
            *p = 0x344358;
        }
        *p |= 0xff000000;
    }
    layer.present(
        &buf,
        fit(x, area.left, area.right - w),
        fit(y, area.top, area.bottom - h),
        (v.opacity * 255 / 100) as u8,
    );
}

fn aura_pixel(depth: i32, thickness: i32, warm: f32) -> u32 {
    let t = depth as f32 / thickness as f32;
    let edge = (1. - t).max(0.);
    let a = (edge.powi(3) * 132. + edge.powi(16) * 90.) as u32;
    let c = |read: f32, active: f32| ((read + (active - read) * warm) * a as f32 / 255.) as u32;
    // Bright gold at the rim fades to ember, with an emerald reading state.
    (a << 24) | (c(47., 255.) << 16) | (c(247., 55. + 139. * edge.powi(7)) << 8) | c(157., 32.)
}
struct Band {
    layer: Layer,
    canvas: Canvas,
    x: i32,
    y: i32,
    side: usize,
}
struct Aura {
    bands: Vec<Band>,
    bounds: RECT,
    amount: f32,
    warm: f32,
    last: Instant,
}
impl Aura {
    fn new() -> Self {
        Self {
            bands: Vec::new(),
            bounds: RECT::default(),
            amount: 0.,
            warm: 0.,
            last: Instant::now(),
        }
    }
    unsafe fn layout(&mut self, r: RECT) {
        self.bands.clear();
        self.bounds = r;
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let k = (h / 52).clamp(15, 44);
        if h <= 2 * k || w <= 2 * k {
            return;
        }
        for (side, (x, y, bw, bh)) in [
            (0, 0, w, k),
            (0, h - k, w, k),
            (0, k, k, h - 2 * k),
            (w - k, k, k, h - 2 * k),
        ]
        .into_iter()
        .enumerate()
        {
            if let Ok(layer) = Layer::new(true)
                && let Some(canvas) = Canvas::new(bw, bh)
            {
                self.bands.push(Band {
                    layer,
                    canvas,
                    x: r.left + x,
                    y: r.top + y,
                    side,
                });
            }
        }
    }
    unsafe fn tick(&mut self, kind: Option<Activity>) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(0.033);
        self.last = now;
        let target = if kind.is_some() { 1. } else { 0. };
        let color = match kind {
            Some(Activity::Input) => 1.,
            Some(Activity::Reading) => 0.,
            None => self.warm,
        };
        if self.amount == 0. {
            self.warm = color;
        }
        let before = (self.amount, self.warm);
        self.amount = approach(
            self.amount,
            target,
            dt / if kind.is_some() { 0.14 } else { 0.52 },
        );
        self.warm = approach(self.warm, color, dt / 0.30);
        if self.amount == 0. {
            self.bands.clear();
            return false;
        }
        let mut redraw = before.1 != self.warm;
        if self.bands.is_empty() || DISPLAY.get() {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            self.layout(monitor(pt).rcMonitor);
            redraw = true;
        }
        if before.0 != self.amount || redraw {
            for band in &mut self.bands {
                let (w, h) = (band.canvas.w, band.canvas.h);
                if redraw {
                    let k = w.min(h);
                    let colors = (0..k)
                        .map(|i| aura_pixel(i, k, self.warm))
                        .collect::<Vec<_>>();
                    for (idx, pixel) in band.canvas.pixels().iter_mut().enumerate() {
                        let x = idx as i32 % w;
                        let y = idx as i32 / w;
                        let d = match band.side {
                            0 => y.min(x).min(w - 1 - x),
                            1 => (h - 1 - y).min(x).min(w - 1 - x),
                            2 => x,
                            _ => w - 1 - x,
                        };
                        *pixel = colors[d as usize];
                    }
                }
                band.layer
                    .present(&band.canvas, band.x, band.y, (255. * self.amount) as u8);
            }
        }
        self.amount != target || self.warm != color
    }
}
fn approach(at: f32, to: f32, step: f32) -> f32 {
    if (at - to).abs() <= step {
        to
    } else {
        at + (to - at).signum() * step
    }
}

pub(super) fn run(ctrl: Weak<AppController>, shutdown: tokio::sync::watch::Receiver<bool>) {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(procedure),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("GestuVoiceSurface"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let Ok(ticker) = Layer::new(false) else {
            return;
        };
        let _ = WTSRegisterSessionNotification(ticker.0, 0);
        let mut last = None;
        let mut aura = Aura::new();
        let mut awake = false;
        let mut next = Instant::now();
        let mut show_glow = true;
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if *shutdown.borrow() {
                break;
            }
            let Some(c) = ctrl.upgrade() else {
                break;
            };
            let activity = activity::current();
            let changing = aura.tick(if show_glow && !LOCKED.get() {
                activity
            } else {
                None
            });
            if Instant::now() >= next
                || FOLD.get()
                || MOVED.get()
                || WHEEL.get() != 0
                || DISPLAY.get()
            {
                next = Instant::now() + Duration::from_millis(170);
                let prefs = c.settings.raw();
                show_glow = prefs.get_bool(GLOW).unwrap_or(true);
                let desired = c.voice_mode() && prefs.get_bool(AWAKE).unwrap_or(true);
                if desired != awake {
                    let flags = if desired {
                        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
                    } else {
                        ES_CONTINUOUS
                    };
                    if SetThreadExecutionState(flags).0 != 0 {
                        awake = desired;
                    }
                }
                if MOVED.take() {
                    let mut rect = RECT::default();
                    if GetWindowRect(ticker.0, &mut rect).is_ok() {
                        c.settings
                            .put_string(POSITION, &format!("{},{}", rect.left, rect.top));
                    }
                }
                if FOLD.take() {
                    prefs.put_bool(COMPACT, !prefs.get_bool(COMPACT).unwrap_or(false));
                }
                let delta = WHEEL.take();
                if delta != 0 {
                    prefs.put_int(
                        OPACITY,
                        (prefs.get_int(OPACITY).unwrap_or(90) + delta).clamp(25, 100),
                    );
                }
                if DISPLAY.take() {
                    last = None;
                }
                if !LOCKED.get() && prefs.get_bool(SHOW).unwrap_or(true) {
                    let view = snapshot(&c, activity);
                    if last.as_ref() != Some(&view) && DRAG.get().is_none() {
                        paint_ticker(&ticker, &view);
                        last = Some(view);
                    }
                } else {
                    ticker.hide();
                    last = None;
                }
            }
            drop(c);
            let _ = MsgWaitForMultipleObjectsEx(
                None,
                if changing { 16 } else { 75 },
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
        }
        if awake {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
        let _ = WTSUnRegisterSessionNotification(ticker.0);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_palettes_are_premultiplied_and_fade_to_zero() {
        for warmth in [0., 0.5, 1.] {
            let mut last = 255;
            for d in 0..=32 {
                let p = aura_pixel(d, 32, warmth);
                let a = p >> 24;
                assert!(
                    a <= last && (p & 255) <= a && ((p >> 8) & 255) <= a && ((p >> 16) & 255) <= a
                );
                last = a;
            }
            assert_eq!(last, 0);
        }
    }
}
