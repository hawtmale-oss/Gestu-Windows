//! Win32 layered windows. The edge strips have no input surface. DIBs are
//! composed offscreen and submitted atomically, never cleared between frames.
#![allow(unsafe_op_in_unsafe_fn)]
mod panel;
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
    static DRAG:Cell<Option<(i32,i32,bool)>>=const{Cell::new(None)};
    static MOVED:Cell<bool>=const{Cell::new(false)};
    static FOLD:Cell<bool>=const{Cell::new(false)};
    static CLICK:Cell<Option<(i32,i32)>>=const{Cell::new(None)};
    static OPACITY_WHEEL:Cell<bool>=const{Cell::new(false)};
    static WHEEL:Cell<i32>=const{Cell::new(0)};
    static DISPLAY:Cell<bool>=const{Cell::new(false)};
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            DRAG.set(Some((l.0 as i16 as i32, (l.0 >> 16) as i16 as i32, false)));
            SetCapture(hwnd);
        }
        WM_MOUSEMOVE => {
            if let Some((x, y, moved)) = DRAG.get() {
                let dx = l.0 as i16 as i32 - x;
                let dy = (l.0 >> 16) as i16 as i32 - y;
                if !moved && dx.abs().max(dy.abs()) < (GetDpiForWindow(hwnd).max(96) as i32 / 24) {
                    return LRESULT(0);
                }
                DRAG.set(Some((x, y, true)));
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
            if let Some((x, y, moved)) = DRAG.take() {
                if moved {
                    MOVED.set(true)
                } else if msg == WM_LBUTTONUP {
                    CLICK.set(Some((x, y)))
                }
                if msg == WM_LBUTTONUP {
                    let _ = ReleaseCapture();
                }
            }
        }
        WM_LBUTTONDBLCLK | WM_RBUTTONUP => FOLD.set(true),
        WM_MOUSEWHEEL => {
            OPACITY_WHEEL.set(w.0 & 8 != 0); // MK_CONTROL
            WHEEL.set(WHEEL.get() + ((w.0 >> 16) as i16 as i32).signum() * 5);
        }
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
pub(super) struct Layer(HWND);
impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}
impl Layer {
    pub(super) unsafe fn new(edge: bool) -> windows::core::Result<Self> {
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
    pub(super) unsafe fn hide(&self) {
        let _ = ShowWindow(self.0, SW_HIDE);
    }
    unsafe fn set_click_through(&self, click_through: bool) -> bool {
        let current = GetWindowLongPtrW(self.0, GWL_EXSTYLE);
        let flag = WS_EX_TRANSPARENT.0 as isize;
        let desired = if click_through {
            current | flag
        } else {
            current & !flag
        };
        if desired != current {
            let _ = SetWindowLongPtrW(self.0, GWL_EXSTYLE, desired);
            let _ = SetWindowPos(
                self.0,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOACTIVATE
                    | SWP_FRAMECHANGED
                    | SWP_NOREDRAW,
            );
            true
        } else {
            false
        }
    }
    pub(super) unsafe fn present(&self, canvas: &Canvas, x: i32, y: i32, opacity: u8) {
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
pub(super) struct Canvas {
    pub(super) dc: HDC,
    bm: HBITMAP,
    old: HGDIOBJ,
    ptr: *mut u32,
    pub(super) w: i32,
    pub(super) h: i32,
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
    pub(super) unsafe fn new(w: i32, h: i32) -> Option<Self> {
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
    pub(super) unsafe fn pixels(&mut self) -> &mut [u32] {
        std::slice::from_raw_parts_mut(self.ptr, (self.w * self.h) as usize)
    }
    pub(super) unsafe fn label(&self, text: &str, mut r: RECT, size: i32, bold: bool, rgb: u32) {
        self.text(text, &mut r, size, bold, rgb, None);
    }

    pub(super) unsafe fn measure_label(&self, text: &str, size: i32, bold: bool) -> (i32, i32) {
        if text.is_empty() {
            return (0, 0);
        }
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
        if font.is_invalid() {
            return (0, 0);
        }
        let old = SelectObject(self.dc, font.into());
        let mut s = text.encode_utf16().collect::<Vec<_>>();
        let len = s.len();
        s.extend_from_slice(&[0, 0]);
        let mut r = RECT::default();
        let h = DrawTextW(
            self.dc,
            &mut s[..len],
            &mut r,
            DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
        );
        SelectObject(self.dc, old);
        let _ = DeleteObject(font.into());
        ((r.right - r.left).max(0), h.max(r.bottom - r.top).max(0))
    }

    unsafe fn text(
        &self,
        text: &str,
        r: &mut RECT,
        size: i32,
        bold: bool,
        rgb: u32,
        wrap: Option<i32>,
    ) -> i32 {
        if text.is_empty() || r.right <= r.left {
            return 0;
        }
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
        if font.is_invalid() {
            return 0;
        }
        let old = SelectObject(self.dc, font.into());
        SetBkMode(self.dc, TRANSPARENT);
        SetTextColor(self.dc, COLORREF(rgb.swap_bytes() >> 8));
        // Keep trailing NUL slack after `len` so DrawTextW's DT_END_ELLIPSIS
        // cannot read or write past the allocation boundary on short/truncated text.
        let mut s = text.encode_utf16().collect::<Vec<_>>();
        let len = s.len();
        s.extend_from_slice(&[0, 0, 0, 0]);
        let mut measured = 0;
        if let Some(offset) = wrap {
            let flags = DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL;
            if r.bottom <= r.top {
                measured = DrawTextW(self.dc, &mut s[..len], r, flags | DT_CALCRECT);
            } else {
                let state = SaveDC(self.dc);
                if state != 0 {
                    let _ = IntersectClipRect(self.dc, r.left, r.top, r.right, r.bottom);
                    r.top -= offset;
                    DrawTextW(self.dc, &mut s[..len], r, flags);
                    let _ = RestoreDC(self.dc, state);
                }
            }
        } else if r.bottom > r.top {
            DrawTextW(
                self.dc,
                &mut s[..len],
                r,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
        SelectObject(self.dc, old);
        let _ = DeleteObject(font.into());
        measured
    }
}
pub(super) unsafe fn monitor(pt: POINT) -> MONITORINFO {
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
// Keep the text and rounded background cached while the meter animates.
struct TickerFrame {
    max_scroll: i32,
    canvas: Canvas,
    x: i32,
    y: i32,
    opacity: u8,
    meter_left: i32,
    meter_y: i32,
    scale: f32,
}
impl TickerFrame {
    unsafe fn draw(&mut self, pulse: &pulse::Pulse, signal: Signal, time: f32) {
        let stride = self.canvas.w as usize;
        pulse.paint(
            self.canvas.pixels(),
            stride,
            self.meter_left,
            self.meter_y,
            self.scale,
            signal,
            time,
        );
    }
}
#[cfg(test)]
unsafe fn render_ticker(v: &View, dpi: i32) -> Option<TickerFrame> {
    render_surface(v, dpi, None)
}
unsafe fn render_surface(
    v: &View,
    dpi: i32,
    panel: Option<&mut panel::Panel>,
) -> Option<TickerFrame> {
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
    let pinned = panel.is_some();
    let w = scale(if pinned {
        v.width.max(382)
    } else if v.compact {
        v.width.min(240)
    } else {
        v.width
    })
    .min(area.right - area.left);
    let history_step = 2 * row + scale(6);
    let mut h = head + v.history.len() as i32 * history_step;
    let mut max_scroll = 0;
    let mut offset = 0;
    if pinned {
        h = scale(398)
            .min((area.bottom - area.top) * 3 / 5)
            .max(head + size * 4 + scale(64))
            .min(area.bottom - area.top);
        if h < head + 2 * size + scale(50) || w < scale(120) {
            return None;
        }
    } else if let Some(card) = &v.card {
        h += row + scale(9);
        if !card.text.is_empty() {
            let probe = Canvas::new(1, 1)?;
            let measure = |s| {
                probe.text(
                    s,
                    &mut RECT {
                        right: w - 2 * pad,
                        ..Default::default()
                    },
                    size,
                    false,
                    0,
                    Some(0),
                )
            };
            let line = measure("M").max(1);
            let lines = (measure(&card.text) + line - 1) / line;
            let visible = lines.min(((area.bottom - area.top) * 2 / 5 / line).clamp(2, 12));
            max_scroll = (lines - visible).max(0);
            let scroll = v.scroll.clamp(0, max_scroll);
            offset = line
                * if card.follow_tail {
                    max_scroll - scroll
                } else {
                    scroll
                };
            h += visible * line;
        }
    }
    let mut buf = Canvas::new(w, h)?;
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
    let label_left = pad + scale(45);
    let label_right = w - 2 * pad;
    let room = (label_right - label_left) as f32 / size as f32;
    let activity = match v.activity {
        Some(Activity::Input) => Some("Controlling"),
        Some(Activity::Reading) => Some("Reading screen"),
        None => None,
    };
    let mut status = v.signal.label();
    let mut extra = activity;
    if !v.signal.animated()
        && let Some(action) = activity
    {
        status = action;
        extra = None;
    } else if extra.is_none()
        && v.working
        && matches!(v.signal, Signal::Listening | Signal::Hearing)
    {
        extra = Some("Working");
    }
    let mut title = if room >= 11. {
        format!("Gestu  ·  {status}")
    } else {
        status.to_owned()
    };
    if let Some(detail) = extra {
        if room >= (title.len() + detail.len() + 4) as f32 * 0.54 {
            title.push_str("  ·  ");
            title.push_str(detail);
        } else if room >= (status.len() + detail.len() + 4) as f32 * 0.54 {
            title = format!("{status}  ·  {detail}");
        }
    }
    buf.label(
        &title,
        rect(label_left, 0, label_right, head),
        size,
        true,
        if activity.is_some() { tint } else { 0xf0f6ff },
    );
    buf.label(
        if pinned {
            "×"
        } else if v.compact {
            "+"
        } else {
            "−"
        },
        rect(w - 2 * pad, 0, w, head),
        size + scale(2),
        true,
        0x98adc6,
    );
    if let Some(card) = &v.card {
        let top = head + scale(3);
        let title = if max_scroll > 0 {
            format!("{}  ·  Scroll to read", card.title)
        } else {
            card.title.clone()
        };
        buf.label(
            &title,
            rect(pad, top, w - pad, top + row),
            size - 1,
            true,
            tint,
        );
        if !card.text.is_empty() {
            buf.text(
                &card.text,
                &mut rect(pad, top + row + scale(1), w - pad, h - scale(3)),
                size,
                false,
                0xe9eff8,
                Some(offset),
            );
        }
    }
    for (i, (q, a, _)) in v.history.iter().enumerate() {
        let top = head + i as i32 * history_step + scale(3);
        for (offset, who, text, color) in [(0, "You", q, 0xbccade), (row, "Gestu", a, tint)] {
            let y = top + offset;
            let split = pad + size * 3;
            buf.label(who, rect(pad, y, split, y + row), size - 1, true, color);
            buf.label(
                text,
                rect(split, y, w - pad, y + row),
                size,
                false,
                0xf0f6ff,
            );
        }
    }
    if let Some(panel) = panel {
        panel.paint(&mut buf, head, size, dpi);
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
        if py >= head && !v.history.is_empty() {
            let alpha = v.history[((py - head) / history_step) as usize].2 as u32;
            let scaled = |channel: u32| channel * alpha / 255;
            *p = (alpha << 24)
                | (scaled((*p >> 16) & 255) << 16)
                | (scaled((*p >> 8) & 255) << 8)
                | scaled(*p & 255);
        }
    }
    Some(TickerFrame {
        max_scroll,
        canvas: buf,
        x: fit(x, area.left, area.right - w),
        y: fit(y, area.top, area.bottom - h),
        opacity: (v.opacity * 255 / 100) as u8,
        meter_left: pad,
        meter_y: head / 2,
        scale: dpi as f32 / 96.,
    })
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
    unsafe fn tick(&mut self, kind: Option<Activity>, monitor_hint: Option<[i32; 4]>) -> bool {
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
        let hinted_bounds = hint_point(monitor_hint).map(|pt| monitor(pt).rcMonitor);
        let monitor_changed = hinted_bounds.is_some_and(|r| r != self.bounds);
        if self.bands.is_empty() || DISPLAY.get() || monitor_changed {
            let bounds = hinted_bounds.unwrap_or_else(|| {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                monitor(pt).rcMonitor
            });
            self.layout(bounds);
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
fn hint_point(monitor_hint: Option<[i32; 4]>) -> Option<POINT> {
    let [x, y, w, h] = monitor_hint?;
    Some(POINT {
        x: x.saturating_add(w.max(0) / 2),
        y: y.saturating_add(h.max(0) / 2),
    })
}

fn approach(at: f32, to: f32, step: f32) -> f32 {
    if (at - to).abs() <= step {
        to
    } else {
        at + (to - at).signum() * step
    }
}

fn should_click_through(activity: Option<Activity>, active_desktop_tool: bool) -> bool {
    matches!(activity, Some(Activity::Input)) || active_desktop_tool
}

fn has_active_desktop_tool(c: &AppController) -> bool {
    let rt = c.active_runtime();
    read_recover(&rt.active_tools)
        .iter()
        .any(|t| t.name.starts_with("desktop_"))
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
        let mut frame: Option<TickerFrame> = None;
        let mut pulse = pulse::Pulse::default();
        let start = Instant::now();
        let mut painted = start;
        let mut shown = false;
        let mut click_through = false;
        let mut aura = Aura::new();
        let mut agent_cursor = agent_cursor::AgentCursor::new();
        let mut awake = false;
        let mut next = Instant::now();
        let mut show_glow = true;
        let mut show_agent_cursor = true;
        let mut last_pref_speed: Option<activity::CursorSpeed> = None;
        let mut reveal = Reveal::default();
        let mut panel: Option<panel::Panel> = None;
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
            let cursor_snap = activity::cursor_visual_snapshot();
            let hooks_armed = !LOCKED.get() && (cursor_snap.control_active || activity::input_active());
            agent_cursor.sync_takeover_hooks(hooks_armed);
            let is_streaming = c.is_streaming.load(Ordering::Relaxed);
            let active_desktop_tool = has_active_desktop_tool(&c);
            let desired_click_through = should_click_through(activity, active_desktop_tool);
            if desired_click_through != click_through {
                if desired_click_through && DRAG.take().is_some() {
                    let _ = ReleaseCapture();
                }
                let _ = ticker.set_click_through(desired_click_through);
                click_through = desired_click_through;
            }
            let changing = aura.tick(
                if show_glow && !LOCKED.get() {
                    activity
                } else {
                    None
                },
                cursor_snap.monitor_hint,
            );
            let cursor_active = agent_cursor.tick(&cursor_snap, show_agent_cursor && !LOCKED.get());
            let now = Instant::now();
            let level = c.capture.meter.level(now);
            let phase = if c.tts.is_speaking() {
                VoicePhase::Speaking
            } else {
                c.voice_phase()
            };
            let signal = if matches!(phase, VoicePhase::Off | VoicePhase::Thinking) && is_streaming
            {
                let rt = c.active_runtime();
                if !rt.has_active_tools() && !read_recover(&rt.stream_text).is_empty() {
                    Signal::Responding
                } else {
                    Signal::Thinking
                }
            } else {
                Signal::from_phase(phase, level)
            };
            let mut dirty = false;
            let mut cursor = POINT::default();
            let inside = shown
                && !click_through
                && !LOCKED.get()
                && GetCursorPos(&mut cursor).is_ok()
                && WindowFromPoint(cursor) == ticker.0;
            let hover_changed = reveal.hover(inside, now);
            if now >= next
                || hover_changed
                || CLICK.get().is_some()
                || (shown
                    && last
                        .as_ref()
                        .is_some_and(|v: &View| v.signal != signal || v.activity != activity))
                || FOLD.get()
                || MOVED.get()
                || WHEEL.get() != 0
                || DISPLAY.get()
            {
                next = now + Duration::from_millis(170);
                let prefs = c.settings.raw();
                show_glow = prefs.get_bool(GLOW).unwrap_or(true);
                show_agent_cursor = prefs.get_bool(AGENT_CURSOR).unwrap_or(true);
                if let Some(raw_speed) = prefs.get_string(AGENT_CURSOR_SPEED)
                    && let Some(speed) = activity::CursorSpeed::from_str_opt(&raw_speed)
                    && last_pref_speed != Some(speed)
                {
                    activity::set_cursor_speed(speed);
                    last_pref_speed = Some(speed);
                }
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
                let private = prefs.get_bool(PRIVATE).unwrap_or(false);
                let mut redraw = false;
                let click = CLICK.take();
                if private || LOCKED.get() || panel.as_ref().is_some_and(|p| !p.belongs_to(&c)) {
                    redraw = panel.take().is_some();
                    if redraw {
                        reveal.fold();
                    }
                } else if let Some((x, y)) = click
                    && shown
                    && let Some(frame) = frame.as_ref()
                {
                    let header = y <= frame.meter_y * 2 + 1;
                    let corner = header && x >= frame.canvas.w - (30.0 * frame.scale) as i32;
                    if let Some(p) = panel.as_mut() {
                        if header {
                            panel = None;
                            reveal.fold();
                        } else if let Some(path) = p.click(x, y) {
                            // Select the item in Explorer. Never execute a file from a ticker.
                            c.runtime.spawn_blocking(move || {
                                let _ = crate::ui::file_paths::reveal_in_explorer(&path);
                            });
                        }
                    } else if corner && last.as_ref().is_some_and(|v| !v.compact) {
                        reveal.fold();
                    } else {
                        panel = Some(panel::Panel::new(
                            read_recover(&c.current_conversation_id).clone(),
                        ));
                    }
                    redraw = true;
                }
                if FOLD.take() {
                    panel = None;
                    redraw = true;
                    let folded = !prefs.get_bool(COMPACT).unwrap_or(false);
                    prefs.put_bool(COMPACT, folded);
                    if folded {
                        reveal.fold();
                    } else {
                        reveal = Reveal::default();
                    }
                }
                let delta = WHEEL.take();
                if delta != 0 {
                    let limit = frame.as_ref().map_or(0, |f: &TickerFrame| f.max_scroll);
                    let opacity = OPACITY_WHEEL.take();
                    if let Some(p) = panel.as_mut()
                        && !opacity
                    {
                        p.wheel(delta);
                        redraw = true;
                    } else if limit > 0 && !opacity {
                        let tail = last
                            .as_ref()
                            .and_then(|v| v.card.as_ref())
                            .is_some_and(|v| v.follow_tail);
                        reveal.scroll = (reveal.scroll
                            + delta.signum() * if tail { 2 } else { -2 })
                        .clamp(0, limit);
                    } else {
                        prefs.put_int(
                            OPACITY,
                            (prefs.get_int(OPACITY).unwrap_or(90) + delta).clamp(25, 100),
                        );
                    }
                }
                if DISPLAY.take() {
                    last = None;
                }
                shown = !LOCKED.get() && prefs.get_bool(SHOW).unwrap_or(true);
                if shown {
                    if last.as_ref().is_some_and(|v| v.signal == Signal::Speaking)
                        && signal != Signal::Speaking
                    {
                        reveal.finish_reading(now);
                    }
                    if !c.voice_mode() || signal == Signal::Speaking {
                        reveal.ended = None;
                    }
                    if let Some(end) = reveal.ended {
                        if now.saturating_duration_since(end) < Duration::from_secs(6) {
                            next = now + Duration::from_millis(45);
                        } else {
                            reveal.ended = None;
                        }
                    }
                    if last.as_ref().is_some_and(|v| {
                        v.signal != signal || v.working != c.is_streaming.load(Ordering::Relaxed)
                    }) {
                        reveal.dismissed = false;
                        reveal.scroll = 0;
                    }
                    if let Some(p) = panel.as_mut() {
                        redraw |= p.sync(&c);
                    }
                    let view = snapshot(&c, activity, signal, &mut reveal, panel.is_some());
                    if (redraw || last.as_ref() != Some(&view)) && DRAG.get().is_none() {
                        let dpi = GetDpiForWindow(ticker.0).clamp(96, 384) as i32;
                        frame = render_surface(&view, dpi, panel.as_mut());
                        dirty = true;
                        last = Some(view);
                    }
                } else {
                    ticker.hide();
                    panel = None;
                    reveal = Reveal::default();
                    last = None;
                    frame = None;
                }
            }
            let visible = shown && !LOCKED.get() && DRAG.get().is_none();
            let animated = visible && signal.animated();
            let elapsed = now.duration_since(painted);
            if visible
                && (dirty || animated && elapsed >= Duration::from_millis(30))
                && let Some(frame) = frame.as_mut()
            {
                pulse.step(signal, level, elapsed.as_secs_f32());
                frame.draw(
                    &pulse,
                    signal,
                    now.duration_since(start).as_secs_f32() % 3600.,
                );
                ticker.present(&frame.canvas, frame.x, frame.y, frame.opacity);
                painted = now;
            }
            drop(c);
            let _ = MsgWaitForMultipleObjectsEx(
                None,
                if changing
                    || cursor_active
                    || hooks_armed
                    || click_through
                    || is_streaming
                    || activity.is_some()
                {
                    16
                } else if animated {
                    24
                } else {
                    32
                },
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

    pub(super) fn fixture(signal: Signal) -> View {
        View {
            pos: None,
            width: 320,
            size: 12,
            opacity: 90,
            compact: false,
            signal,
            working: true,
            card: Some(feed::Card {
                title: "Task · responding".into(),
                text: "The latest line should stay visible.".into(),
                follow_tail: true,
            }),
            scroll: 0,
            history: Vec::new(),
            activity: None,
        }
    }

    #[test]
    fn history_fades_without_dimming_the_hover_target() {
        unsafe {
            let mut v = fixture(Signal::Listening);
            v.card = None;
            v.history = vec![
                ("New".into(), "Ready.".into(), 220),
                ("Earlier".into(), "Done.".into(), 65),
            ];
            let mut frame = render_ticker(&v, 96).unwrap();
            let w = frame.canvas.w as usize;
            let pixels = frame.canvas.pixels();
            assert_eq!(pixels[w * 12 + w / 2] >> 24, 255);
            assert_eq!(pixels[w * 39 + w / 2] >> 24, 220);
            assert_eq!(pixels[w * 85 + w / 2] >> 24, 65);
        }
    }

    #[test]
    fn long_speech_grows_scrolls_and_returns_to_a_single_header() {
        unsafe {
            for dpi in [96, 144, 192] {
                let mut v = fixture(Signal::Speaking);
                v.card.as_mut().unwrap().follow_tail = false;
                v.card.as_mut().unwrap().text = "Brief answer.".into();
                let short = render_ticker(&v, dpi).unwrap();
                assert_eq!(short.max_scroll, 0);
                v.card.as_mut().unwrap().text =
                    format!("First paragraph. {}Last.", "More detail here. ".repeat(130));
                let mut first = render_ticker(&v, dpi).unwrap();
                assert!(first.canvas.h > short.canvas.h);
                assert!(first.max_scroll > 0);
                v.scroll = first.max_scroll;
                let mut end = render_ticker(&v, dpi).unwrap();
                assert_eq!(end.canvas.h, first.canvas.h);
                assert_ne!(first.canvas.pixels(), end.canvas.pixels());
                let work = monitor(POINT { x: 0, y: 0 }).rcWork;
                assert!(end.y + end.canvas.h <= work.bottom);
                v.compact = true;
                v.card = None;
                let idle = render_ticker(&v, dpi).unwrap();
                assert!(idle.canvas.h < short.canvas.h);
            }
        }
    }

    #[test]
    fn animated_header_preserves_text_and_tracks_the_latest_lines() {
        unsafe {
            for dpi in [96, 144, 192] {
                let mut v = fixture(Signal::Listening);
                v.width = 230;
                v.size = 20;
                v.card.as_mut().unwrap().text = "Earlier words. ".repeat(12);
                let mut frame = render_ticker(&v, dpi).unwrap();
                let pulse = pulse::Pulse::default();
                frame.draw(&pulse, v.signal, 0.);
                let before = frame.canvas.pixels().to_vec();
                frame.draw(&pulse, v.signal, 0.8);
                let split = (frame.meter_y * 2 * frame.canvas.w) as usize;
                assert_ne!(&before[..split], &frame.canvas.pixels()[..split]);
                assert_eq!(&before[split..], &frame.canvas.pixels()[split..]);
                v.card
                    .as_mut()
                    .unwrap()
                    .text
                    .push_str("A brand new response.");
                let mut next = render_ticker(&v, dpi).unwrap();
                assert_ne!(&before[split..], &next.canvas.pixels()[split..]);
            }
        }
    }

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

    #[test]
    fn click_through_activates_for_desktop_input_and_clears_when_idle() {
        assert!(!should_click_through(None, false));
        assert!(!should_click_through(Some(Activity::Reading), false));
        assert!(should_click_through(Some(Activity::Input), false));
        assert!(should_click_through(None, true));
        assert!(should_click_through(Some(Activity::Reading), true));
        assert!(should_click_through(Some(Activity::Input), true));
    }

    #[test]
    fn ticker_layer_toggles_ws_ex_transparent_cleanly() {
        unsafe {
            let class = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(procedure),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("GestuVoiceSurface"),
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
            let layer = Layer::new(false).expect("ticker layer should create cleanly");
            let flag = WS_EX_TRANSPARENT.0 as isize;

            assert_eq!(GetWindowLongPtrW(layer.0, GWL_EXSTYLE) & flag, 0);
            assert!(layer.set_click_through(true));
            assert_ne!(GetWindowLongPtrW(layer.0, GWL_EXSTYLE) & flag, 0);
            assert!(!layer.set_click_through(true));

            assert!(layer.set_click_through(false));
            assert_eq!(GetWindowLongPtrW(layer.0, GWL_EXSTYLE) & flag, 0);
            assert!(!layer.set_click_through(false));
        }
    }

    #[test]
    fn monitor_hint_resolves_point_and_rect_centers() {
        assert_eq!(hint_point(None), None);
        assert_eq!(hint_point(Some([1920, 400, 0, 0])), Some(POINT { x: 1920, y: 400 }));
        assert_eq!(
            hint_point(Some([100, 200, 300, 80])),
            Some(POINT { x: 250, y: 240 })
        );
        // Negative width/height is clamped safely without moving backwards.
        assert_eq!(
            hint_point(Some([-500, 100, -40, -20])),
            Some(POINT { x: -500, y: 100 })
        );
    }
}
