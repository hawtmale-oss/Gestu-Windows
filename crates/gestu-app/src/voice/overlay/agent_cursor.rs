//! Dedicated 60fps visual agent cursor, element selection highlight, click ripple,
//! drag trail overlay, and scoped `WH_MOUSE_LL` / `WH_KEYBOARD_LL` user takeover hook.
//!
//! All overlay surfaces are tightly bounded, click-through (`WS_EX_TRANSPARENT |
//! WS_EX_NOACTIVATE`), and capture-excluded (`WDA_EXCLUDEFROMCAPTURE`) so they
//! never pollute screenshots or hit-testing and never allocate full-screen DIBs.
#![allow(unsafe_op_in_unsafe_fn)]

use super::native::{Canvas, Layer};
use gestu_tools::activity::{self, ClickRipple, CursorMode, CursorVisualSnapshot, DragTrail, SelectionHighlight};
use std::cell::RefCell;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::{GdiFlush, MONITOR_DEFAULTTONEAREST, MonitorFromPoint},
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Input::KeyboardAndMouse::VK_ESCAPE,
        WindowsAndMessaging::*,
    },
};

/// Logical dimensions of the Cursor + Ripple + Action Pill surface.
const CURSOR_LOGICAL_W: i32 = 340;
const CURSOR_LOGICAL_H: i32 = 140;
/// Logical hotspot position inside the cursor surface (gives room for the 26px ripple + glow).
const HOTSPOT_LOGICAL_X: f32 = 36.0;
const HOTSPOT_LOGICAL_Y: f32 = 36.0;

/// Animation timings (milliseconds).
const CLICK_RIPPLE_DURATION_MS: u64 = 280;
const HIGHLIGHT_FADE_IN_MS: u64 = 90;
const HIGHLIGHT_HOLD_MS: u64 = 250;
const HIGHLIGHT_FADE_OUT_MS: u64 = 250; // hold + fade_out = 500ms
const HIGHLIGHT_TOTAL_MS: u64 = HIGHLIGHT_FADE_IN_MS + HIGHLIGHT_HOLD_MS + HIGHLIGHT_FADE_OUT_MS;
const DRAG_FADE_OUT_MS: u64 = 300;
const CURSOR_IDLE_HOLD_MS: u64 = 1400;
const CURSOR_IDLE_FADE_MS: u64 = 400; // auto-fades gracefully ~1.8s after last cue
const CURSOR_IDLE_TOTAL_MS: u64 = CURSOR_IDLE_HOLD_MS + CURSOR_IDLE_FADE_MS;

/// Pixel cap for the drag trail surface (well under `Canvas::new`'s 8_000_000 cap).
const MAX_DRAG_PIXELS: i64 = 2_000_000;

/// Physical mouse displacement threshold (Euclidean px) for immediate sticky user takeover.
pub(crate) const MOUSE_TAKEOVER_THRESHOLD_PX: f32 = 24.0;
/// Stillness window after which minor isolated bumps reset the displacement anchor.
const MOUSE_ANCHOR_STALE_MS: u64 = 500;
/// Double-tap `VK_ESCAPE` detection window in milliseconds.
pub(crate) const DOUBLE_ESC_WINDOW_MS: u64 = 1000;

/// Low-level hook injected-event flags (matching WinUser.h).
pub(crate) const FLAG_LLMHF_INJECTED: u32 = 0x0000_0001;
pub(crate) const FLAG_LLMHF_LOWER_IL_INJECTED: u32 = 0x0000_0002;
pub(crate) const FLAG_LLKHF_INJECTED: u32 = 0x0000_0010;
pub(crate) const FLAG_LLKHF_LOWER_IL_INJECTED: u32 = 0x0000_0002;

/// Color palette by `CursorMode` (`0xRRGGBB`).
pub(crate) fn mode_rgb(mode: CursorMode) -> u32 {
    match mode {
        CursorMode::Uia => 0x38E8A5,      // Emerald — zero-hijack UIA
        CursorMode::Physical => 0xFFB361, // Amber — physical SendInput
        CursorMode::Target | CursorMode::Guide => 0x78D8FF, // Cyan — targeting / Guide
    }
}

const RIGHT_CLICK_RIPPLE_RGB: u32 = 0xC084FC; // Violet tint on right-click
const OUTLINE_RGB: u32 = 0x0B111C;
const SHADOW_RGB: u32 = 0x040812;
const PILL_BG_RGB: u32 = 0x101722;
const PILL_TEXT_RGB: u32 = 0xF0F6FF;

/// Sharp modern Gestu pointer arrow polygon in logical pixels, tip at `(0.0, 0.0)`.
const POINTER_VERTS: [[f32; 2]; 7] = [
    [0.0, 0.0],
    [0.0, 21.0],
    [5.4, 16.0],
    [9.2, 23.6],
    [12.0, 22.2],
    [8.3, 14.8],
    [15.4, 14.8],
];

/// Cubic ease-out curve: `1 - (1 - t)^3`.
pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() < f32::EPSILON {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        ((ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// Converts `0xRRGGBB` + normalized `alpha` (`0..=1`) into premultiplied `0xAARRGGBB`.
pub(crate) fn premul_rgb(rgb: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    if a == 0 {
        return 0;
    }
    let r = (((rgb >> 16) & 0xff) * a + 127) / 255;
    let g = (((rgb >> 8) & 0xff) * a + 127) / 255;
    let b = ((rgb & 0xff) * a + 127) / 255;
    (a << 24) | (r.min(a) << 16) | (g.min(a) << 8) | b.min(a)
}

/// Porter-Duff source-over on premultiplied `0xAARRGGBB` pixels.
pub(crate) fn alpha_over(dst: u32, src: u32) -> u32 {
    let sa = src >> 24;
    if sa == 0 {
        return dst;
    }
    if sa == 255 || dst == 0 {
        return src;
    }
    let inv = 255 - sa;
    let da = dst >> 24;
    let oa = (sa + (da * inv + 127) / 255).min(255);
    let blend = |shift: u32| {
        let sc = (src >> shift) & 0xff;
        let dc = (dst >> shift) & 0xff;
        (sc + (dc * inv + 127) / 255).min(oa)
    };
    (oa << 24) | (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

/// Exact signed distance to a simple 2D polygon (`< 0` inside, `> 0` outside).
pub(crate) fn sdf_polygon(p: [f32; 2], verts: &[[f32; 2]]) -> f32 {
    let n = verts.len();
    if n < 3 {
        return f32::INFINITY;
    }
    let dx0 = p[0] - verts[0][0];
    let dy0 = p[1] - verts[0][1];
    let mut d = dx0 * dx0 + dy0 * dy0;
    let mut s = 1.0f32;
    let mut j = n - 1;
    for i in 0..n {
        let vi = verts[i];
        let vj = verts[j];
        let ex = vj[0] - vi[0];
        let ey = vj[1] - vi[1];
        let wx = p[0] - vi[0];
        let wy = p[1] - vi[1];
        let denom = ex * ex + ey * ey;
        let t = if denom > 0.0 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bx = wx - ex * t;
        let by = wy - ey * t;
        d = d.min(bx * bx + by * by);

        let c1 = p[1] >= vi[1];
        let c2 = p[1] < vj[1];
        let c3 = ex * wy > ey * wx;
        if (c1 && c2 && c3) || (!c1 && !c2 && !c3) {
            s = -s;
        }
        j = i;
    }
    s * d.sqrt()
}

/// Exact signed distance to the Gestu pointer arrow (hotspot at `[0.0, 0.0]`).
pub(crate) fn sdf_pointer(p: [f32; 2]) -> f32 {
    sdf_polygon(p, &POINTER_VERTS)
}

/// Exact signed distance to a rounded box centered at `(0, 0)` with half-extents `(hx, hy)` and corner radius `r`.
pub(crate) fn sdf_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let r = r.min(hx).min(hy).max(0.0);
    let qx = px.abs() - (hx - r);
    let qy = py.abs() - (hy - r);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

/// Selection highlight opacity envelope: 90ms ease-out fade-in, 250ms hold, 250ms fade-out (500ms hold/fade).
pub(crate) fn selection_highlight_opacity(age_ms: u64) -> f32 {
    if age_ms >= HIGHLIGHT_TOTAL_MS {
        return 0.0;
    }
    if age_ms < HIGHLIGHT_FADE_IN_MS {
        ease_out_cubic(age_ms as f32 / HIGHLIGHT_FADE_IN_MS as f32)
    } else if age_ms < HIGHLIGHT_FADE_IN_MS + HIGHLIGHT_HOLD_MS {
        1.0
    } else {
        let fade_age = age_ms - (HIGHLIGHT_FADE_IN_MS + HIGHLIGHT_HOLD_MS);
        1.0 - ease_out_cubic(fade_age as f32 / HIGHLIGHT_FADE_OUT_MS as f32)
    }
}

/// Cursor auto-fade opacity when `control_active == false` (~1.8s after last cue).
pub(crate) fn cursor_idle_opacity(age_ms: u64, control_active: bool) -> f32 {
    if control_active {
        return 1.0;
    }
    if age_ms >= CURSOR_IDLE_TOTAL_MS {
        return 0.0;
    }
    if age_ms <= CURSOR_IDLE_HOLD_MS {
        1.0
    } else {
        let t = (age_ms - CURSOR_IDLE_HOLD_MS) as f32 / CURSOR_IDLE_FADE_MS as f32;
        1.0 - ease_out_cubic(t)
    }
}

/// Computes a bounded screen rect `[x, y, w, h]` and local segment endpoints `(local_from, local_to)`
/// for a drag trail, clamping cleanly so `w * h <= max_pixels`.
pub(crate) fn drag_bbox_clamped(
    from: [i32; 2],
    to: [i32; 2],
    pad: i32,
    max_pixels: i64,
) -> ([i32; 4], [f32; 2], [f32; 2]) {
    let pad = pad.clamp(4, 256);
    let max_pixels = max_pixels.max((2 * pad as i64 + 1) * (2 * pad as i64 + 1));

    let dx = from[0] as f64 - to[0] as f64;
    let dy = from[1] as f64 - to[1] as f64;

    let dims_for = |k: f64| -> (i32, i32, i32, i32, f32, f32) {
        let fx = to[0] as f64 + dx * k;
        let fy = to[1] as f64 + dy * k;
        let min_x = (fx.floor() as i32).min(to[0]) - pad;
        let min_y = (fy.floor() as i32).min(to[1]) - pad;
        let max_x = (fx.ceil() as i32).max(to[0]) + pad;
        let max_y = (fy.ceil() as i32).max(to[1]) + pad;
        let w = (max_x - min_x + 1).max(1);
        let h = (max_y - min_y + 1).max(1);
        (min_x, min_y, w, h, fx as f32, fy as f32)
    };

    let (_, _, raw_w, raw_h, _, _) = dims_for(1.0);
    let k = if (raw_w as i64) * (raw_h as i64) <= max_pixels {
        1.0
    } else {
        let mut lo = 0.0f64;
        let mut hi = 1.0f64;
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let (_, _, w, h, _, _) = dims_for(mid);
            if (w as i64) * (h as i64) <= max_pixels {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };

    let (min_x, min_y, w, h, fx, fy) = dims_for(k);
    let local_from = [fx - min_x as f32, fy - min_y as f32];
    let local_to = [to[0] as f32 - min_x as f32, to[1] as f32 - min_y as f32];
    ([min_x, min_y, w, h], local_from, local_to)
}

/// Truncates pill text cleanly with a trailing ellipsis.
fn truncate_pill_label(label: &str, max_chars: usize) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

// ---------------------------------------------------------------------------
// Pure User Takeover Detection State Machines (100% unit-testable)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub(crate) struct MouseTakeoverDetector {
    anchor: Option<([i32; 2], u64)>,
}

impl MouseTakeoverDetector {
    pub(crate) fn reset(&mut self, initial: Option<([i32; 2], u64)>) {
        self.anchor = initial;
    }

    /// Processes one `WH_MOUSE_LL` event.
    /// Returns `true` if genuine physical user input should trigger sticky takeover.
    pub(crate) fn on_event(&mut self, msg: u32, pt: [i32; 2], flags: u32, now_ms: u64) -> bool {
        let injected = (flags & (FLAG_LLMHF_INJECTED | FLAG_LLMHF_LOWER_IL_INJECTED)) != 0;
        if injected {
            if msg == WM_MOUSEMOVE {
                // Re-anchor to Gestu's own injected cursor position so tiny desk vibration
                // right after a synthetic move never false-triggers takeover.
                self.anchor = Some((pt, now_ms));
            }
            return false;
        }

        match msg {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => true,
            WM_MOUSEMOVE => {
                if let Some((anchor_pt, anchor_ms)) = self.anchor {
                    if now_ms.saturating_sub(anchor_ms) > MOUSE_ANCHOR_STALE_MS {
                        self.anchor = Some((pt, now_ms));
                        return false;
                    }
                    let dist = ((pt[0] - anchor_pt[0]) as f32).hypot((pt[1] - anchor_pt[1]) as f32);
                    dist > MOUSE_TAKEOVER_THRESHOLD_PX
                } else {
                    self.anchor = Some((pt, now_ms));
                    false
                }
            }
            _ => false,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct DoubleEscDetector {
    esc_is_down: bool,
    first_tap_ms: Option<u64>,
}

impl DoubleEscDetector {
    pub(crate) fn reset(&mut self) {
        self.esc_is_down = false;
        self.first_tap_ms = None;
    }

    /// Processes one `WH_KEYBOARD_LL` event.
    /// Returns `true` on genuine (non-injected) double-tap `VK_ESCAPE` within `1000ms`.
    pub(crate) fn on_event(&mut self, msg: u32, vk: u32, flags: u32, now_ms: u64) -> bool {
        let injected = (flags & (FLAG_LLKHF_INJECTED | FLAG_LLKHF_LOWER_IL_INJECTED)) != 0;
        if injected {
            return false;
        }
        let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let is_up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if vk == VK_ESCAPE.0 as u32 {
            if is_up {
                self.esc_is_down = false;
                return false;
            }
            if is_down {
                if self.esc_is_down {
                    // Ignore OS key auto-repeat while held down.
                    return false;
                }
                self.esc_is_down = true;
                if let Some(prev_ms) = self.first_tap_ms
                    && now_ms.saturating_sub(prev_ms) <= DOUBLE_ESC_WINDOW_MS
                {
                    self.first_tap_ms = None;
                    return true;
                }
                self.first_tap_ms = Some(now_ms);
            }
        } else if is_down {
            // Intervening non-Esc keypress breaks a double-Esc sequence.
            self.first_tap_ms = None;
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Scoped Win32 Low-Level Hook Installation (Overlay Pump Thread Only)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HookThreadState {
    mouse: MouseTakeoverDetector,
    keyboard: DoubleEscDetector,
    latched: bool,
    triggered_reason: Option<&'static str>,
    last_ext_move_notify_ms: u64,
}

thread_local! {
    static HOOK_STATE: RefCell<HookThreadState> = RefCell::new(HookThreadState::default());
}

fn trigger_sticky_takeover(state: &mut HookThreadState, reason: &'static str) {
    if state.latched {
        return;
    }
    state.latched = true;
    state.triggered_reason = Some(reason);
    gestu_llm::control::interrupt();
    activity::clear_visual_cues();
}

unsafe extern "system" fn mouse_ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        let now_ms = activity::visual_now_ms();
        let injected =
            (info.flags & (FLAG_LLMHF_INJECTED | FLAG_LLMHF_LOWER_IL_INJECTED)) != 0;
        let mut should_notify_external = false;
        HOOK_STATE.with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                if !injected {
                    match msg {
                        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
                        | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                            should_notify_external = true;
                        }
                        WM_MOUSEMOVE
                            if now_ms.saturating_sub(state.last_ext_move_notify_ms) >= 50 =>
                        {
                            state.last_ext_move_notify_ms = now_ms;
                            should_notify_external = true;
                        }
                        _ => {}
                    }
                }
                if !state.latched
                    && state
                        .mouse
                        .on_event(msg, [info.pt.x, info.pt.y], info.flags, now_ms)
                {
                    let reason = if msg == WM_MOUSEMOVE {
                        "physical mouse movement (>24px)"
                    } else {
                        "physical mouse click"
                    };
                    trigger_sticky_takeover(&mut state, reason);
                }
            }
        });
        if should_notify_external {
            // Non-blocking (atomic fast-path + try_lock fallback) so WH_MOUSE_LL never stalls.
            activity::notify_physical_mouse_input(info.pt.x, info.pt.y);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn keyboard_ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        let now_ms = activity::visual_now_ms();
        HOOK_STATE.with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut()
                && !state.latched
                && state
                    .keyboard
                    .on_event(msg, info.vkCode, info.flags.0, now_ms)
            {
                trigger_sticky_takeover(&mut state, "double-tap Escape");
            }
        });
    }
    CallNextHookEx(None, code, wparam, lparam)
}

struct TakeoverHooks {
    mouse: Option<HHOOK>,
    keyboard: Option<HHOOK>,
}

impl TakeoverHooks {
    fn new() -> Self {
        Self {
            mouse: None,
            keyboard: None,
        }
    }

    fn is_armed(&self) -> bool {
        self.mouse.is_some() || self.keyboard.is_some()
    }

    unsafe fn arm(&mut self) {
        if self.is_armed() {
            return;
        }
        let now_ms = activity::visual_now_ms();
        let mut pt = POINT::default();
        let initial = GetCursorPos(&mut pt)
            .ok()
            .map(|_| ([pt.x, pt.y], now_ms));
        HOOK_STATE.with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.mouse.reset(initial);
                state.keyboard.reset();
                state.latched = false;
                state.triggered_reason = None;
            }
        });
        match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_proc), None, 0) {
            Ok(h) => self.mouse = Some(h),
            Err(e) => tracing::warn!(error = %e, "Failed to install WH_MOUSE_LL takeover hook"),
        }
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_ll_proc), None, 0) {
            Ok(h) => self.keyboard = Some(h),
            Err(e) => tracing::warn!(error = %e, "Failed to install WH_KEYBOARD_LL takeover hook"),
        }
    }

    unsafe fn disarm(&mut self) {
        if let Some(h) = self.mouse.take() {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(h) = self.keyboard.take() {
            let _ = UnhookWindowsHookEx(h);
        }
        HOOK_STATE.with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.mouse.reset(None);
                state.keyboard.reset();
                state.latched = false;
            }
        });
    }

    unsafe fn sync(&mut self, should_arm: bool) {
        let reason = HOOK_STATE.with(|cell| {
            cell.try_borrow_mut()
                .ok()
                .and_then(|mut s| s.triggered_reason.take())
        });
        if let Some(reason) = reason {
            tracing::info!(reason, "Sticky user takeover triggered; desktop control paused");
        }
        if should_arm {
            self.arm();
        } else {
            self.disarm();
        }
    }
}

impl Drop for TakeoverHooks {
    fn drop(&mut self) {
        unsafe {
            self.disarm();
        }
    }
}

// ---------------------------------------------------------------------------
// DPI Helper
// ---------------------------------------------------------------------------

unsafe fn dpi_at(x: i32, y: i32) -> i32 {
    let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
    let mut dx = 96u32;
    let mut dy = 96u32;
    if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() {
        (dx as i32).clamp(96, 384)
    } else {
        96
    }
}

// ---------------------------------------------------------------------------
// Layer 1: Cursor + Click Ripple + Floating Action Tag Pill
// ---------------------------------------------------------------------------

struct CachedPill {
    key: (String, CursorMode, i32),
    canvas: Canvas,
}

struct CursorLayer {
    layer: Option<Layer>,
    canvas: Option<Canvas>,
    dpi: i32,
    pill: Option<CachedPill>,
    visible: bool,
    // Glide animation state
    current_pos: Option<[f32; 2]>,
    glide_from: [f32; 2],
    glide_to: [f32; 2],
    glide_started_ms: u64,
    glide_duration_ms: u32,
    last_target: Option<[i32; 2]>,
    // Redraw deduplication
    last_rendered: Option<(i32, i32, CursorMode, u8, u64, String, i32)>,
}

impl CursorLayer {
    fn new() -> Self {
        Self {
            layer: None,
            canvas: None,
            dpi: 96,
            pill: None,
            visible: false,
            current_pos: None,
            glide_from: [0.0, 0.0],
            glide_to: [0.0, 0.0],
            glide_started_ms: 0,
            glide_duration_ms: 0,
            last_target: None,
            last_rendered: None,
        }
    }

    unsafe fn hide(&mut self) {
        if self.visible {
            if let Some(layer) = &self.layer {
                layer.hide();
            }
            self.visible = false;
            self.last_rendered = None;
        }
        self.current_pos = None;
        self.last_target = None;
    }

    unsafe fn ensure_surface(&mut self, dpi: i32) -> bool {
        if self.layer.is_none() {
            match Layer::new(true) {
                Ok(l) => self.layer = Some(l),
                Err(_) => return false,
            }
        }
        let scale_px = |n: i32| (n * dpi + 48) / 96;
        let w = scale_px(CURSOR_LOGICAL_W);
        let h = scale_px(CURSOR_LOGICAL_H);
        let need_canvas = self
            .canvas
            .as_ref()
            .is_none_or(|c| c.w != w || c.h != h || self.dpi != dpi);
        if need_canvas {
            self.canvas = Canvas::new(w, h);
            self.dpi = dpi;
            self.pill = None;
            self.last_rendered = None;
        }
        self.canvas.is_some()
    }

    unsafe fn ensure_pill(&mut self, label: &str, mode: CursorMode, dpi: i32) -> Option<&mut Canvas> {
        let text = truncate_pill_label(label, 34);
        if text.is_empty() {
            self.pill = None;
            return None;
        }
        let key = (text.clone(), mode, dpi);
        let hit = self.pill.as_ref().is_some_and(|p| p.key == key);
        if !hit {
            self.pill = render_pill_canvas(&text, mode, dpi).map(|canvas| CachedPill { key, canvas });
        }
        self.pill.as_mut().map(|p| &mut p.canvas)
    }

    unsafe fn tick(&mut self, snap: &CursorVisualSnapshot, now_ms: u64, enabled: bool) -> bool {
        if !enabled {
            self.hide();
            return false;
        }

        let active_ripple = snap.ripple.as_ref().filter(|r| {
            r.at_ms > 0 && now_ms.saturating_sub(r.at_ms) < CLICK_RIPPLE_DURATION_MS
        });

        let target = snap
            .target
            .or_else(|| active_ripple.map(|r| [r.x, r.y]));
        let Some(target_i32) = target else {
            self.hide();
            return false;
        };

        let age_ms = now_ms.saturating_sub(snap.updated_ms);
        let fade_opacity = if active_ripple.is_some() {
            1.0
        } else {
            cursor_idle_opacity(age_ms, snap.control_active)
        };
        if fade_opacity <= 0.002 {
            self.hide();
            return false;
        }

        // Update cubic ease-out glide target whenever the target coordinates actually change
        // (immune to unrelated `updated_ms` bumps from ripples or selection highlights).
        if self.last_target != Some(target_i32) {
            let target_f = [target_i32[0] as f32, target_i32[1] as f32];
            let start_f = if let Some(cur) = self.current_pos {
                cur
            } else if let Some(from) = snap.from
                && from != target_i32
            {
                [from[0] as f32, from[1] as f32]
            } else {
                target_f
            };
            let dist = (target_f[0] - start_f[0]).hypot(target_f[1] - start_f[1]);
            self.glide_from = start_f;
            self.glide_to = target_f;
            self.glide_started_ms = now_ms;
            self.glide_duration_ms = if dist >= 0.5 {
                snap.glide_ms.max(1)
            } else {
                0
            };
            self.last_target = Some(target_i32);
        }

        let (pos, gliding) = if self.glide_duration_ms > 0 {
            let elapsed = now_ms.saturating_sub(self.glide_started_ms);
            if elapsed >= self.glide_duration_ms as u64 {
                self.glide_duration_ms = 0;
                (self.glide_to, false)
            } else {
                let t = elapsed as f32 / self.glide_duration_ms as f32;
                let e = ease_out_cubic(t);
                (
                    [
                        self.glide_from[0] + (self.glide_to[0] - self.glide_from[0]) * e,
                        self.glide_from[1] + (self.glide_to[1] - self.glide_from[1]) * e,
                    ],
                    true,
                )
            }
        } else {
            (self.glide_to, false)
        };
        self.current_pos = Some(pos);

        let pos_x = pos[0].round() as i32;
        let pos_y = pos[1].round() as i32;
        let dpi = dpi_at(pos_x, pos_y);
        if !self.ensure_surface(dpi) {
            return false;
        }
        let scale = dpi as f32 / 96.0;
        let hx = (HOTSPOT_LOGICAL_X * scale).round() as i32;
        let hy = (HOTSPOT_LOGICAL_Y * scale).round() as i32;
        let origin_x = pos_x - hx;
        let origin_y = pos_y - hy;

        let effective_label = if !snap.label.trim().is_empty() {
            snap.label.clone()
        } else if let Some(hl) = snap.highlight.as_ref()
            && now_ms.saturating_sub(hl.at_ms) < HIGHLIGHT_TOTAL_MS
        {
            match (hl.mark, hl.label.trim().is_empty()) {
                (Some(m), false) => format!("[{m}] {}", hl.label.trim()),
                (Some(m), true) => format!("Mark [{m}]"),
                (None, false) => hl.label.trim().to_owned(),
                (None, true) => String::new(),
            }
        } else {
            String::new()
        };

        let opacity_u8 = (fade_opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        let ripple_frame_key = active_ripple.map_or(0, |r| now_ms.saturating_sub(r.at_ms) + 1);
        let render_key = (
            origin_x,
            origin_y,
            snap.mode,
            opacity_u8,
            ripple_frame_key,
            effective_label.clone(),
            dpi,
        );
        let fading = !snap.control_active && age_ms > CURSOR_IDLE_HOLD_MS;
        let keep_ticking = gliding || active_ripple.is_some() || !snap.control_active;

        if self.last_rendered.as_ref() == Some(&render_key) {
            return keep_ticking || fading;
        }

        // Ensure cached pill is rendered (GDI draw runs only when label/mode/dpi changes).
        let pill_dims = self
            .ensure_pill(&effective_label, snap.mode, dpi)
            .map(|p| (p.w, p.h));

        let Some(canvas) = self.canvas.as_mut() else {
            return false;
        };
        let cw = canvas.w;
        let ch = canvas.h;
        let dst = canvas.pixels();
        dst.fill(0);

        // 1. Expanding click ripple (pinned to physical click coords relative to canvas origin).
        if let Some(rip) = active_ripple {
            let rx = (rip.x - origin_x) as f32;
            let ry = (rip.y - origin_y) as f32;
            let rip_age = now_ms.saturating_sub(rip.at_ms);
            paint_click_ripple(dst, cw, ch, rx, ry, scale, rip, rip_age);
        }

        // 2. Floating action tag pill beside pointer tail.
        if let Some((pw, ph)) = pill_dims
            && let Some(pill) = self.pill.as_mut()
        {
            let pill_x = hx + (17.0 * scale).round() as i32;
            let pill_y = hy + (20.0 * scale).round() as i32;
            let src = pill.canvas.pixels();
            let y0 = pill_y.max(0);
            let y1 = (pill_y + ph).min(ch);
            let x0 = pill_x.max(0);
            let x1 = (pill_x + pw).min(cw);
            for y in y0..y1 {
                let sy = (y - pill_y) as usize * pw as usize;
                let dy = y as usize * cw as usize;
                for x in x0..x1 {
                    let sp = src[sy + (x - pill_x) as usize];
                    if sp != 0 {
                        let di = dy + x as usize;
                        dst[di] = alpha_over(dst[di], sp);
                    }
                }
            }
        }

        // 3. Crisp SDF Gestu pointer arrow with soft drop shadow + dark outline on top.
        if snap.target.is_some() {
            paint_pointer(dst, cw, ch, hx as f32, hy as f32, scale, snap.mode);
        }

        if let Some(layer) = &self.layer {
            layer.present(canvas, origin_x, origin_y, opacity_u8);
            self.visible = true;
            self.last_rendered = Some(render_key);
        }

        keep_ticking || fading
    }
}

/// Renders an anti-aliased opaque rounded pill with GDI `Segoe UI` text, mode dot,
/// accent rim, and valid premultiplied alpha.
unsafe fn render_pill_canvas(text: &str, mode: CursorMode, dpi: i32) -> Option<Canvas> {
    let scale = dpi as f32 / 96.0;
    let s = |v: i32| (v * dpi + 48) / 96;
    let font_size = s(11).max(10);
    let probe = Canvas::new(1, 1)?;
    let (text_w, _) = probe.measure_label(text, font_size, true);
    let pad_left = s(19); // room for glowing mode dot
    let pad_right = s(10);
    let max_w = s(CURSOR_LOGICAL_W - 60);
    let pw = (text_w + pad_left + pad_right).clamp(s(44), max_w);
    let ph = s(23).max(font_size + s(10));

    let mut buf = Canvas::new(pw, ph)?;
    buf.pixels().fill(PILL_BG_RGB);
    buf.label(
        text,
        RECT {
            left: pad_left,
            top: 0,
            right: pw - pad_right + s(2),
            bottom: ph,
        },
        font_size,
        true,
        PILL_TEXT_RGB,
    );
    let _ = GdiFlush();

    let accent = mode_rgb(mode);
    let border_rgb = lerp_rgb(PILL_BG_RGB, accent, 0.58);
    let hx = pw as f32 * 0.5;
    let hy = ph as f32 * 0.5;
    let radius = hy - 0.5;
    let dot_cx = 9.5 * scale;
    let dot_cy = hy;
    let dot_r = 3.1 * scale;
    let dot_glow_r = 5.4 * scale;
    let border_w = 1.25 * scale;

    for (idx, pixel) in buf.pixels().iter_mut().enumerate() {
        let px = (idx as i32 % pw) as f32 + 0.5;
        let py = (idx as i32 / pw) as f32 + 0.5;
        let sd = sdf_rounded_box(px - hx, py - hy, hx - 0.5, hy - 0.5, radius);
        let cov = smoothstep(0.65, -0.65, sd);
        if cov <= 0.001 {
            *pixel = 0;
            continue;
        }
        let mut rgb = *pixel & 0x00ff_ffff;
        // Accent border ring along the pill perimeter
        let border_t = smoothstep(-border_w - 0.6, -border_w + 0.6, sd);
        if border_t > 0.0 {
            rgb = lerp_rgb(rgb, border_rgb, border_t * 0.9);
        }
        // Mode color status dot on the left
        let d_dot = (px - dot_cx).hypot(py - dot_cy);
        if d_dot < dot_glow_r {
            let dot_core = smoothstep(dot_r + 0.6, dot_r - 0.6, d_dot);
            let dot_halo = 0.28 * ((dot_glow_r - d_dot) / (dot_glow_r - dot_r)).clamp(0.0, 1.0);
            rgb = lerp_rgb(rgb, accent, (dot_core + dot_halo * (1.0 - dot_core)).clamp(0.0, 1.0));
        }
        let alpha = (232.0 / 255.0) * cov;
        *pixel = premul_rgb(rgb, alpha);
    }

    Some(buf)
}

/// Paints the anti-aliased SDF Gestu pointer arrow (drop shadow + dark outline + mode fill).
pub(crate) fn paint_pointer(
    pixels: &mut [u32],
    w: i32,
    h: i32,
    hx: f32,
    hy: f32,
    scale: f32,
    mode: CursorMode,
) {
    let body_rgb = mode_rgb(mode);
    let sheen_rgb = lerp_rgb(body_rgb, 0xFFFFFF, 0.22);
    let aa = 0.85 / scale.max(0.5);
    let x0 = ((hx - 5.0 * scale).floor() as i32).max(0);
    let x1 = ((hx + 22.0 * scale).ceil() as i32).min(w);
    let y0 = ((hy - 5.0 * scale).floor() as i32).max(0);
    let y1 = ((hy + 31.0 * scale).ceil() as i32).min(h);

    for py in y0..y1 {
        let ly = (py as f32 + 0.5 - hy) / scale;
        let row = py as usize * w as usize;
        for px in x0..x1 {
            let lx = (px as f32 + 0.5 - hx) / scale;

            // Soft drop shadow
            let sd_shadow = sdf_pointer([lx - 1.3, ly - 2.1]);
            let mut out = if sd_shadow < 3.6 {
                let sa = 0.34 * smoothstep(3.6, -0.4, sd_shadow);
                premul_rgb(SHADOW_RGB, sa)
            } else {
                0
            };

            let sd = sdf_pointer([lx, ly]);
            if sd < 1.5 + aa {
                // Dark crisp outer outline
                let outline_cov = smoothstep(1.35 + aa, 1.35 - aa, sd);
                if outline_cov > 0.0 {
                    out = alpha_over(out, premul_rgb(OUTLINE_RGB, outline_cov));
                }
                // Color-coded body fill with subtle specular ridge
                let body_cov = smoothstep(aa, -aa, sd);
                if body_cov > 0.0 {
                    let ridge = smoothstep(7.0, 1.0, lx) * smoothstep(-0.3, -2.2, sd);
                    let rgb = lerp_rgb(body_rgb, sheen_rgb, ridge);
                    out = alpha_over(out, premul_rgb(rgb, body_cov));
                }
            }

            if out != 0 {
                let idx = row + px as usize;
                pixels[idx] = alpha_over(pixels[idx], out);
            }
        }
    }
}

/// Paints the expanding click ripple (`280ms`, `r: 4->26px`, dual ring on `double`, violet on `right`).
pub(crate) fn paint_click_ripple(
    pixels: &mut [u32],
    w: i32,
    h: i32,
    cx: f32,
    cy: f32,
    scale: f32,
    ripple: &ClickRipple,
    age_ms: u64,
) {
    if age_ms >= CLICK_RIPPLE_DURATION_MS {
        return;
    }
    let t = age_ms as f32 / CLICK_RIPPLE_DURATION_MS as f32;
    let rgb = if ripple.right {
        RIGHT_CLICK_RIPPLE_RGB
    } else {
        mode_rgb(ripple.mode)
    };
    let max_logical_r = 26.0 + 4.5;
    let span = (max_logical_r * scale).ceil() as i32;
    let x0 = (cx.floor() as i32 - span).max(0);
    let x1 = (cx.ceil() as i32 + span).min(w);
    let y0 = (cy.floor() as i32 - span).max(0);
    let y1 = (cy.ceil() as i32 + span).min(h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let r1 = 4.0 + 22.0 * ease_out_cubic(t);
    let a1 = (220.0 / 255.0) * (1.0 - t).powf(1.35);

    let ring2 = if ripple.double && t > 0.22 {
        let t2 = ((t - 0.22) / 0.78).clamp(0.0, 1.0);
        Some((4.0 + 22.0 * ease_out_cubic(t2), (195.0 / 255.0) * (1.0 - t2).powf(1.35)))
    } else {
        None
    };

    let aa = 0.9 / scale.max(0.5);
    for py in y0..y1 {
        let dy = (py as f32 + 0.5 - cy) / scale;
        let row = py as usize * w as usize;
        for px in x0..x1 {
            let dx = (px as f32 + 0.5 - cx) / scale;
            let dist = dx.hypot(dy);
            if dist > max_logical_r {
                continue;
            }
            let mut alpha = 0.0f32;
            // Primary expanding ring + soft halo + subtle inner disc wash
            let ring_d1 = (dist - r1).abs();
            let stroke1 = smoothstep(1.35 + aa, 1.35 - aa, ring_d1);
            let halo1 = 0.28 * smoothstep(4.2, 1.0, ring_d1);
            let inner1 = if dist < r1 { 0.13 } else { 0.0 };
            alpha = alpha.max(a1 * (stroke1 + halo1 * (1.0 - stroke1) + inner1 * (1.0 - stroke1)));

            // Secondary ring on double-click
            if let Some((r2, a2)) = ring2 {
                let ring_d2 = (dist - r2).abs();
                let stroke2 = smoothstep(1.25 + aa, 1.25 - aa, ring_d2);
                let halo2 = 0.24 * smoothstep(3.6, 0.9, ring_d2);
                alpha = alpha.max(a2 * (stroke2 + halo2 * (1.0 - stroke2)));
            }

            if alpha > 0.004 {
                let idx = row + px as usize;
                pixels[idx] = alpha_over(pixels[idx], premul_rgb(rgb, alpha.min(1.0)));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Layer 2: Element Selection Highlight (4 Thin Border Strips — Safe at Any Res)
// ---------------------------------------------------------------------------

struct HighlightBand {
    layer: Layer,
    canvas: Canvas,
    x: i32,
    y: i32,
}

struct SelectionHighlightLayer {
    bands: Vec<HighlightBand>,
    key: Option<([i32; 4], CursorMode, i32)>,
    last_opacity: u8,
}

impl SelectionHighlightLayer {
    fn new() -> Self {
        Self {
            bands: Vec::new(),
            key: None,
            last_opacity: 0,
        }
    }

    unsafe fn hide(&mut self) {
        if !self.bands.is_empty() {
            for band in &self.bands {
                band.layer.hide();
            }
            self.bands.clear();
            self.key = None;
            self.last_opacity = 0;
        }
    }

    unsafe fn rebuild(&mut self, rect: [i32; 4], mode: CursorMode, dpi: i32) {
        self.bands.clear();
        self.key = Some((rect, mode, dpi));
        self.last_opacity = 0;

        let [rx, ry, rw, rh] = rect;
        if rw <= 0 || rh <= 0 {
            return;
        }
        let scale = dpi as f32 / 96.0;
        let t = (7.0 * scale).round().clamp(5.0, 16.0) as i32;
        let pad = (t - 2).max(2);
        let ox = rx.saturating_sub(pad);
        let oy = ry.saturating_sub(pad);
        let ow = rw.saturating_add(2 * pad).clamp(4, 16_384);
        let oh = rh.saturating_add(2 * pad).clamp(4, 16_384);

        let tv = t.min((oh + 1) / 2);
        let th = t.min((ow + 1) / 2);
        let corner_len = (16.0 * scale).round() as i32;
        let rgb = mode_rgb(mode);
        let corner_rgb = lerp_rgb(rgb, 0xFFFFFF, 0.38);

        // 0=top, 1=bottom, 2=left, 3=right (strictly non-overlapping).
        let specs = [
            (0usize, ox, oy, ow, tv),
            (1usize, ox, oy + oh - tv, ow, if oh > tv { tv } else { 0 }),
            (2usize, ox, oy + tv, th, (oh - 2 * tv).max(0)),
            (
                3usize,
                ox + ow - th,
                oy + tv,
                if ow > th { th } else { 0 },
                (oh - 2 * tv).max(0),
            ),
        ];

        for (side, x, y, bw, bh) in specs {
            if bw <= 0 || bh <= 0 {
                continue;
            }
            let Ok(layer) = Layer::new(true) else {
                continue;
            };
            let Some(mut canvas) = Canvas::new(bw, bh) else {
                continue;
            };
            paint_highlight_strip(
                canvas.pixels(),
                bw,
                bh,
                side,
                tv,
                th,
                pad,
                corner_len,
                rgb,
                corner_rgb,
            );
            self.bands.push(HighlightBand { layer, canvas, x, y });
        }
    }

    unsafe fn tick(&mut self, hl: Option<&SelectionHighlight>, now_ms: u64, enabled: bool) -> bool {
        if !enabled {
            self.hide();
            return false;
        }
        let Some(hl) = hl else {
            self.hide();
            return false;
        };
        if hl.at_ms == 0 || hl.rect[2] <= 0 || hl.rect[3] <= 0 {
            self.hide();
            return false;
        }
        let age_ms = now_ms.saturating_sub(hl.at_ms);
        let opacity = selection_highlight_opacity(age_ms);
        if opacity <= 0.002 {
            self.hide();
            return false;
        }
        let cx = hl.rect[0].saturating_add(hl.rect[2] / 2);
        let cy = hl.rect[1].saturating_add(hl.rect[3] / 2);
        let dpi = dpi_at(cx, cy);
        let want_key = (hl.rect, hl.mode, dpi);
        if self.key != Some(want_key) || self.bands.is_empty() {
            self.rebuild(hl.rect, hl.mode, dpi);
        }
        let alpha_u8 = (opacity * 255.0).round().clamp(1.0, 255.0) as u8;
        if alpha_u8 != self.last_opacity {
            for band in &self.bands {
                band.layer.present(&band.canvas, band.x, band.y, alpha_u8);
            }
            self.last_opacity = alpha_u8;
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_highlight_strip(
    pixels: &mut [u32],
    bw: i32,
    bh: i32,
    side: usize,
    tv: i32,
    th: i32,
    pad: i32,
    corner_len: i32,
    rgb: u32,
    corner_rgb: u32,
) {
    let inner_line = (pad as f32).max(1.0);
    for (idx, px_out) in pixels.iter_mut().enumerate() {
        let x = idx as i32 % bw;
        let y = idx as i32 / bw;

        // Distance from the crisp inner border (0 = on the element border, >0 = outward glow).
        let (outward, near_corner) = match side {
            0 => {
                // Top strip: inner edge is at y = bh - 1 (or pad), corners at left & right ends
                let dy = (bh - 1 - y).max(0);
                let dx_l = (th - 1 - x).max(0);
                let dx_r = (x - (bw - th)).max(0);
                let dist = dy.max(dx_l).max(dx_r) as f32;
                let corner = x < corner_len || x >= bw - corner_len;
                (dist, corner)
            }
            1 => {
                // Bottom strip
                let dy = y;
                let dx_l = (th - 1 - x).max(0);
                let dx_r = (x - (bw - th)).max(0);
                let dist = dy.max(dx_l).max(dx_r) as f32;
                let corner = x < corner_len || x >= bw - corner_len;
                (dist, corner)
            }
            2 => {
                // Left strip (between top and bottom strips)
                let dist = (bw - 1 - x).max(0) as f32;
                let corner = y < (corner_len - tv).max(0) || y >= bh - (corner_len - tv).max(0);
                (dist, corner)
            }
            _ => {
                // Right strip
                let dist = x as f32;
                let corner = y < (corner_len - tv).max(0) || y >= bh - (corner_len - tv).max(0);
                (dist, corner)
            }
        };

        let core_w = if near_corner { 2.4 } else { 1.7 };
        let core = smoothstep(core_w + 0.6, core_w - 0.6, outward);
        let glow_t = (1.0 - outward / (inner_line + 1.5)).clamp(0.0, 1.0);
        let glow = glow_t * glow_t * if near_corner { 0.62 } else { 0.42 };
        let alpha = (core * if near_corner { 0.96 } else { 0.86 } + glow * (1.0 - core)).min(1.0);
        let color = if near_corner && core > 0.3 {
            lerp_rgb(rgb, corner_rgb, core * 0.8)
        } else {
            rgb
        };
        *px_out = premul_rgb(color, alpha);
    }
}

// ---------------------------------------------------------------------------
// Layer 3: Drag Trail Layer (Bounded to bbox(from, to) + 24px, Capped)
// ---------------------------------------------------------------------------

struct DragTrailLayer {
    layer: Option<Layer>,
    canvas: Option<Canvas>,
    rect: [i32; 4],
    last_geom: Option<([i32; 2], [i32; 2], i32)>,
    last_opacity: u8,
    visible: bool,
}

impl DragTrailLayer {
    fn new() -> Self {
        Self {
            layer: None,
            canvas: None,
            rect: [0; 4],
            last_geom: None,
            last_opacity: 0,
            visible: false,
        }
    }

    unsafe fn hide(&mut self) {
        if self.visible {
            if let Some(layer) = &self.layer {
                layer.hide();
            }
            self.visible = false;
            self.last_geom = None;
            self.last_opacity = 0;
        }
    }

    unsafe fn tick(&mut self, drag: Option<&DragTrail>, now_ms: u64, enabled: bool) -> bool {
        let Some(drag) = drag.filter(|_| enabled) else {
            self.hide();
            return false;
        };
        if drag.at_ms == 0 {
            self.hide();
            return false;
        }
        let opacity = if drag.active {
            1.0
        } else {
            let age = now_ms.saturating_sub(drag.at_ms);
            if age >= DRAG_FADE_OUT_MS {
                self.hide();
                return false;
            }
            1.0 - ease_out_cubic(age as f32 / DRAG_FADE_OUT_MS as f32)
        };
        let alpha_u8 = (opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        if alpha_u8 == 0 {
            self.hide();
            return false;
        }

        let dpi = dpi_at(drag.to[0], drag.to[1]);
        let geom_key = (drag.from, drag.to, dpi);
        let need_redraw = self.last_geom != Some(geom_key) || self.canvas.is_none();

        if self.layer.is_none() {
            match Layer::new(true) {
                Ok(l) => self.layer = Some(l),
                Err(_) => return false,
            }
        }

        if need_redraw {
            let scale = dpi as f32 / 96.0;
            let pad = (24.0 * scale).round() as i32;
            let (rect, local_from, local_to) =
                drag_bbox_clamped(drag.from, drag.to, pad, MAX_DRAG_PIXELS);
            let [_, _, w, h] = rect;
            let reuse = self
                .canvas
                .as_ref()
                .is_some_and(|c| c.w == w && c.h == h);
            if !reuse {
                self.canvas = Canvas::new(w, h);
            }
            let Some(canvas) = self.canvas.as_mut() else {
                self.hide();
                return false;
            };
            paint_drag_trail(canvas.pixels(), w, h, local_from, local_to, scale);
            self.rect = rect;
            self.last_geom = Some(geom_key);
            self.last_opacity = 0; // force present
        }

        if let (Some(layer), Some(canvas)) = (&self.layer, &self.canvas)
            && (need_redraw || alpha_u8 != self.last_opacity)
        {
            layer.present(canvas, self.rect[0], self.rect[1], alpha_u8);
            self.visible = true;
            self.last_opacity = alpha_u8;
        }

        true
    }
}

/// Paints a tapered glowing drag trail from `p0` to `p1` into a `w x h` premultiplied BGRA buffer.
pub(crate) fn paint_drag_trail(
    pixels: &mut [u32],
    w: i32,
    h: i32,
    p0: [f32; 2],
    p1: [f32; 2],
    scale: f32,
) {
    pixels.fill(0);
    let abx = p1[0] - p0[0];
    let aby = p1[1] - p0[1];
    let len_sq = abx * abx + aby * aby;
    let max_glow = 12.0 * scale;
    let rgb = mode_rgb(CursorMode::Physical); // Amber `#FFB361`
    let core_hot = 0xFFF3E0;

    let y0 = ((p0[1].min(p1[1]) - max_glow).floor() as i32).max(0);
    let y1 = ((p0[1].max(p1[1]) + max_glow).ceil() as i32).min(h);
    let x_min_all = ((p0[0].min(p1[0]) - max_glow).floor() as i32).max(0);
    let x_max_all = ((p0[0].max(p1[0]) + max_glow).ceil() as i32).min(w);

    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        // Narrow horizontal band around the segment on row `py` for O(length * radius) speed.
        let (rx0, rx1) = if aby.abs() > 1.0 {
            let t_mid = ((fy - p0[1]) / aby).clamp(0.0, 1.0);
            let x_mid = p0[0] + abx * t_mid;
            let slope_pad = (abx.abs() / aby.abs()).min(32.0) * max_glow + max_glow;
            (
                ((x_mid - slope_pad).floor() as i32).max(x_min_all),
                ((x_mid + slope_pad).ceil() as i32).min(x_max_all),
            )
        } else {
            (x_min_all, x_max_all)
        };
        let row = py as usize * w as usize;
        for px in rx0..rx1 {
            let fx = px as f32 + 0.5;
            let t = if len_sq > 0.001 {
                (((fx - p0[0]) * abx + (fy - p0[1]) * aby) / len_sq).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let qx = p0[0] + abx * t;
            let qy = p0[1] + aby * t;
            let dist = (fx - qx).hypot(fy - qy);
            let core_r = (1.1 + 3.0 * t) * scale;
            let glow_r = core_r + 6.5 * scale;

            let mut alpha = 0.0f32;
            let mut color = rgb;
            if dist < glow_r {
                let along = 0.28 + 0.72 * t;
                let core = smoothstep(core_r + 0.7, core_r - 0.7, dist);
                let glow = ((glow_r - dist) / (glow_r - core_r)).clamp(0.0, 1.0).powi(2) * 0.45;
                alpha = along * (core * 0.92 + glow * (1.0 - core));
                let hot = smoothstep(core_r * 0.75, 0.0, dist) * t;
                color = lerp_rgb(rgb, core_hot, hot * 0.65);
            }

            // Subtle start anchor dot at `p0`
            let d_start = (fx - p0[0]).hypot(fy - p0[1]);
            let start_r = 3.2 * scale;
            if d_start < start_r + 1.5 * scale {
                let dot = smoothstep(start_r + 0.7, start_r - 0.7, d_start) * 0.62;
                if dot > alpha {
                    alpha = dot;
                    color = rgb;
                }
            }

            if alpha > 0.004 {
                pixels[row + px as usize] = premul_rgb(color, alpha.min(1.0));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unified AgentCursor Controller (Ticked at 60fps Inside native.rs)
// ---------------------------------------------------------------------------

pub(super) struct AgentCursor {
    cursor: CursorLayer,
    highlight: SelectionHighlightLayer,
    drag: DragTrailLayer,
    hooks: TakeoverHooks,
}

impl AgentCursor {
    pub(super) fn new() -> Self {
        Self {
            cursor: CursorLayer::new(),
            highlight: SelectionHighlightLayer::new(),
            drag: DragTrailLayer::new(),
            hooks: TakeoverHooks::new(),
        }
    }

    pub(super) unsafe fn sync_takeover_hooks(&mut self, should_arm: bool) {
        self.hooks.sync(should_arm);
    }

    /// Ticks all 3 tightly-bounded visual layers. Returns `true` while any animation
    /// or fade is active so the overlay pump stays at 60fps (`16ms`).
    pub(super) unsafe fn tick(&mut self, snap: &CursorVisualSnapshot, enabled: bool) -> bool {
        let now_ms = activity::visual_now_ms();
        let hl_active = self.highlight.tick(snap.highlight.as_ref(), now_ms, enabled);
        let drag_active = self.drag.tick(snap.drag.as_ref(), now_ms, enabled);
        let cursor_active = self.cursor.tick(snap, now_ms, enabled);
        hl_active || drag_active || cursor_active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_premultiplied(px: u32) {
        let a = px >> 24;
        let r = (px >> 16) & 0xff;
        let g = (px >> 8) & 0xff;
        let b = px & 0xff;
        assert!(r <= a && g <= a && b <= a, "invalid premul 0x{px:08x}");
    }

    #[test]
    fn ease_out_cubic_bounds_and_curve() {
        assert_eq!(ease_out_cubic(-0.5), 0.0);
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        // Monotonic increasing
        let mut prev = 0.0;
        for step in 1..=20 {
            let v = ease_out_cubic(step as f32 / 20.0);
            assert!(v >= prev);
            prev = v;
        }
    }

    #[test]
    fn pointer_sdf_geometry_and_premultiplied_rendering() {
        // Tip is right on the boundary (0.0); interior body is negative; far outside is positive.
        assert!(sdf_pointer([0.0, 0.0]).abs() < 1e-4);
        assert!(sdf_pointer([4.0, 10.0]) < -1.5, "body interior must be negative");
        assert!(sdf_pointer([9.5, 19.5]) < -0.3, "tail interior must be negative");
        assert!(sdf_pointer([-4.0, 0.0]) > 3.5, "left of tip must be outside");
        assert!(sdf_pointer([20.0, 20.0]) > 4.0, "far outside must be positive");

        // Render pointer + click ripple at 100% and 150% DPI and verify premultiplied invariants.
        for scale in [1.0f32, 1.5] {
            let w = (120.0 * scale) as i32;
            let h = (120.0 * scale) as i32;
            let mut buf = vec![0u32; (w * h) as usize];
            let rip = ClickRipple {
                x: 0,
                y: 0,
                double: true,
                right: true,
                mode: CursorMode::Uia,
                at_ms: 1,
            };
            paint_click_ripple(&mut buf, w, h, 36.0 * scale, 36.0 * scale, scale, &rip, 110);
            paint_pointer(&mut buf, w, h, 36.0 * scale, 36.0 * scale, scale, CursorMode::Uia);

            let non_zero = buf.iter().filter(|&&p| p != 0).count();
            assert!(non_zero > 200, "rendered pixels should be substantial");
            for &px in &buf {
                assert_premultiplied(px);
            }
            // Corner pixel far from cursor/ripple must stay transparent.
            assert_eq!(buf[(h as usize - 1) * w as usize + (w as usize - 1)], 0);
        }
    }

    #[test]
    fn pill_canvas_renders_opaque_text_with_valid_premultiplied_alpha() {
        unsafe {
            let mut pill = render_pill_canvas("UIA · Performance", CursorMode::Uia, 144)
                .expect("pill canvas should render");
            let w = pill.w as usize;
            let h = pill.h as usize;
            let px = pill.pixels();
            // Corners outside rounded capsule must be transparent.
            assert_eq!(px[0], 0);
            assert_eq!(px[w - 1], 0);
            // Center must have visible non-zero premultiplied alpha.
            assert!(px[(h / 2) * w + (w / 2)] >> 24 >= 200);
            for &p in px.iter() {
                assert_premultiplied(p);
            }
        }
    }

    #[test]
    fn selection_highlight_and_cursor_idle_envelopes() {
        assert_eq!(selection_highlight_opacity(0), 0.0);
        assert!(selection_highlight_opacity(45) > 0.7);
        assert_eq!(selection_highlight_opacity(90), 1.0);
        assert_eq!(selection_highlight_opacity(300), 1.0);
        assert!(selection_highlight_opacity(450) > 0.0 && selection_highlight_opacity(450) < 1.0);
        assert_eq!(selection_highlight_opacity(590), 0.0);

        assert_eq!(cursor_idle_opacity(10_000, true), 1.0);
        assert_eq!(cursor_idle_opacity(1000, false), 1.0);
        assert!(cursor_idle_opacity(1600, false) > 0.0 && cursor_idle_opacity(1600, false) < 1.0);
        assert_eq!(cursor_idle_opacity(1800, false), 0.0);
    }

    #[test]
    fn drag_bbox_clamps_under_pixel_cap_and_renders_valid_premul() {
        // Normal drag stays exact.
        let (rect, lfrom, lto) = drag_bbox_clamped([100, 100], [300, 200], 24, MAX_DRAG_PIXELS);
        assert_eq!(rect, [76, 76, 249, 149]);
        assert!((lfrom[0] - 24.0).abs() < 0.01 && (lfrom[1] - 24.0).abs() < 0.01);
        assert!((lto[0] - 224.0).abs() < 0.01 && (lto[1] - 124.0).abs() < 0.01);

        // Huge 8K cross-monitor drag clamps strictly under MAX_DRAG_PIXELS while preserving `to`.
        let (huge_rect, _, huge_to) =
            drag_bbox_clamped([0, 0], [7680, 4320], 24, MAX_DRAG_PIXELS);
        assert!((huge_rect[2] as i64) * (huge_rect[3] as i64) <= MAX_DRAG_PIXELS);
        assert!(huge_to[0] >= 0.0 && huge_to[0] <= huge_rect[2] as f32);
        assert!(huge_to[1] >= 0.0 && huge_to[1] <= huge_rect[3] as f32);

        let mut buf = vec![0u32; (rect[2] * rect[3]) as usize];
        paint_drag_trail(&mut buf, rect[2], rect[3], lfrom, lto, 1.0);
        assert!(buf.iter().any(|&p| (p >> 24) > 150));
        for &p in &buf {
            assert_premultiplied(p);
        }
    }

    #[test]
    fn mouse_takeover_threshold_ignores_injected_and_triggers_over_24px() {
        let mut det = MouseTakeoverDetector::default();
        det.reset(Some(([100, 100], 1000)));

        // Injected moves & clicks NEVER trigger takeover and re-anchor cleanly.
        assert!(!det.on_event(WM_MOUSEMOVE, [900, 900], FLAG_LLMHF_INJECTED, 1020));
        assert!(!det.on_event(WM_LBUTTONDOWN, [900, 900], FLAG_LLMHF_INJECTED, 1025));
        assert!(!det.on_event(
            WM_MOUSEMOVE,
            [1200, 900],
            FLAG_LLMHF_LOWER_IL_INJECTED,
            1030
        ));

        // Tiny physical bump (<= 24px) around the new injected anchor does NOT trigger.
        assert!(!det.on_event(WM_MOUSEMOVE, [1216, 917], 0, 1050)); // hypot(16, 17) = 23.35 <= 24
        assert!(!det.on_event(WM_MOUSEMOVE, [1224, 900], 0, 1060)); // exactly 24.0 <= 24

        // Physical movement > 24px Euclidean displacement DOES trigger!
        assert!(det.on_event(WM_MOUSEMOVE, [1217, 918], 0, 1070)); // hypot(17, 18) = 24.76 > 24

        // Physical mouse button click immediately triggers.
        det.reset(Some(([500, 500], 2000)));
        assert!(det.on_event(WM_LBUTTONDOWN, [500, 500], 0, 2010));
        assert!(det.on_event(WM_RBUTTONDOWN, [500, 500], 0, 2015));

        // Stale anchor (>500ms stillness) resets cleanly instead of accumulating tiny old bumps.
        det.reset(Some(([100, 100], 3000)));
        assert!(!det.on_event(WM_MOUSEMOVE, [115, 100], 0, 3050)); // 15px
        assert!(!det.on_event(WM_MOUSEMOVE, [130, 100], 0, 3600)); // >500ms gap -> new anchor at 130
        assert!(!det.on_event(WM_MOUSEMOVE, [145, 100], 0, 3650)); // 15px from 130 -> still safe
        assert!(det.on_event(WM_MOUSEMOVE, [155, 100], 0, 3680)); // 25px from 130 -> triggers!
    }

    #[test]
    fn double_esc_detector_state_machine() {
        let esc = VK_ESCAPE.0 as u32;
        let mut det = DoubleEscDetector::default();

        // Single tap does not trigger.
        assert!(!det.on_event(WM_KEYDOWN, esc, 0, 100));
        // OS key auto-repeat while held down MUST NOT trigger double-tap.
        assert!(!det.on_event(WM_KEYDOWN, esc, 0, 250));
        assert!(!det.on_event(WM_KEYDOWN, esc, 0, 400));
        assert!(!det.on_event(WM_KEYUP, esc, 0, 450));

        // Second tap within 1000ms of first tap DOES trigger!
        assert!(det.on_event(WM_KEYDOWN, esc, 0, 800));
        assert!(!det.on_event(WM_KEYUP, esc, 0, 850));

        // After triggering, state resets — one more tap alone does NOT immediately trigger.
        assert!(!det.on_event(WM_KEYDOWN, esc, 0, 1000));
        assert!(!det.on_event(WM_KEYUP, esc, 0, 1040));

        // Gap > 1000ms does NOT trigger, but starts a new first-tap window.
        assert!(!det.on_event(WM_KEYDOWN, esc, 0, 2050));
        assert!(!det.on_event(WM_KEYUP, esc, 0, 2090));
        // Rapid follow-up within 1000ms of 2050 DOES trigger!
        assert!(det.on_event(WM_KEYDOWN, esc, 0, 2400));
        assert!(!det.on_event(WM_KEYUP, esc, 0, 2450));

        // Injected Esc events are completely ignored.
        assert!(!det.on_event(WM_KEYDOWN, esc, FLAG_LLKHF_INJECTED, 3000));
        assert!(!det.on_event(WM_KEYUP, esc, FLAG_LLKHF_INJECTED, 3020));
        assert!(!det.on_event(WM_KEYDOWN, esc, FLAG_LLKHF_INJECTED, 3100));
        assert!(!det.on_event(WM_KEYDOWN, esc, FLAG_LLKHF_LOWER_IL_INJECTED, 3150));

        // Intervening non-Esc keypress breaks double-Esc sequence.
        assert!(!det.on_event(WM_KEYDOWN, esc, 0, 4000));
        assert!(!det.on_event(WM_KEYUP, esc, 0, 4030));
        assert!(!det.on_event(WM_KEYDOWN, 0x41 /* 'A' */, 0, 4100));
        assert!(!det.on_event(WM_KEYDOWN, esc, 0, 4200));
    }
}
