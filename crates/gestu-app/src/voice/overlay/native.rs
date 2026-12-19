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
        self.text(text, &mut r, size, bold, rgb, None);
    }

    unsafe fn text(
        &self,
        text: &str,
        r: &mut RECT,
        size: i32,
        bold: bool,
        rgb: u32,
        wrap: Option<bool>,
    ) {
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
        if let Some(follow_tail) = wrap {
            // Measure with the same typeface and width used to draw. Advance
            // by whole lines so the latest words stay visible as text grows.
            let flags = DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL;
            let mut measured = *r;
            let height = DrawTextW(self.dc, &mut s, &mut measured, flags | DT_CALCRECT);
            let state = SaveDC(self.dc);
            if state != 0 {
                let _ = IntersectClipRect(self.dc, r.left, r.top, r.right, r.bottom);
                if follow_tail && height > r.bottom - r.top {
                    let mut line = *r;
                    let line_h = DrawTextW(
                        self.dc,
                        &mut [b'M' as u16],
                        &mut line,
                        DT_CALCRECT | DT_SINGLELINE,
                    )
                    .max(1);
                    r.top -= (height - line_h * 2).max(0);
                }
                DrawTextW(self.dc, &mut s, r, flags);
                let _ = RestoreDC(self.dc, state);
            }
        } else {
            DrawTextW(
                self.dc,
                &mut s,
                r,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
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
// Keep the text and rounded background cached while the meter animates.
struct TickerFrame {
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
unsafe fn render_ticker(v: &View, dpi: i32) -> Option<TickerFrame> {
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
        + if v.card.is_some() {
            scale(9) + row * 3
        } else if v.items.is_empty() {
            0
        } else {
            scale(7) + (row * 2 + scale(5)) * v.items.len() as i32
        };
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
        if v.compact { "+" } else { "−" },
        rect(w - 2 * pad, 0, w, head),
        size + scale(2),
        true,
        0x98adc6,
    );
    if let Some(card) = &v.card {
        let top = head + scale(3);
        buf.label(
            &card.title,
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
                Some(card.follow_tail),
            );
        }
    }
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
    Some(TickerFrame {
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
        let mut frame = None;
        let mut pulse = pulse::Pulse::default();
        let start = Instant::now();
        let mut painted = start;
        let mut shown = false;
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
            let now = Instant::now();
            let level = c.capture.meter.level(now);
            let phase = if c.tts.is_speaking() {
                VoicePhase::Speaking
            } else {
                c.voice_phase()
            };
            let signal = if matches!(phase, VoicePhase::Off | VoicePhase::Thinking)
                && !c.dialogue.busy()
                && c.is_streaming.load(Ordering::Relaxed)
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
            if now >= next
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
                shown = !LOCKED.get() && prefs.get_bool(SHOW).unwrap_or(true);
                if shown {
                    let view = snapshot(&c, activity, signal);
                    if last.as_ref() != Some(&view) && DRAG.get().is_none() {
                        let dpi = GetDpiForWindow(ticker.0).clamp(96, 384) as i32;
                        frame = render_ticker(&view, dpi);
                        dirty = true;
                        last = Some(view);
                    }
                } else {
                    ticker.hide();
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
                if changing {
                    16
                } else if animated {
                    32
                } else {
                    75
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

    fn fixture(signal: Signal) -> View {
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
            items: vec![],
            activity: None,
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
}
