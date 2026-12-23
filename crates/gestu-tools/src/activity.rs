//! Process-local signals and ephemeral visual cursor telemetry.
//! No screenshots, keystrokes, or persistent target histories are retained.
use std::{
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    Reading,
    Input,
}
#[derive(Default)]
struct Signal {
    running: usize,
    ended: Option<Instant>,
}
impl Signal {
    fn visible(&self, now: Instant) -> bool {
        self.running > 0
            || self
                .ended
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(1350))
    }
}
#[derive(Default)]
struct Signals {
    input: Signal,
    reading: Signal,
}
impl Signals {
    fn get(&mut self, kind: Activity) -> &mut Signal {
        match kind {
            Activity::Input => &mut self.input,
            Activity::Reading => &mut self.reading,
        }
    }
    fn visible(&self, now: Instant) -> Option<Activity> {
        if self.input.visible(now) {
            Some(Activity::Input)
        } else if self.reading.visible(now) {
            Some(Activity::Reading)
        } else {
            None
        }
    }
}
static SIGNALS: LazyLock<Mutex<Signals>> = LazyLock::new(Default::default);
fn signals() -> std::sync::MutexGuard<'static, Signals> {
    SIGNALS.lock().unwrap_or_else(|e| e.into_inner())
}

#[must_use]
pub struct Guard(Activity);
impl Drop for Guard {
    fn drop(&mut self) {
        let mut s = signals();
        let entry = s.get(self.0);
        entry.running -= 1;
        entry.ended = Some(Instant::now());
    }
}
fn enter(kind: Activity) -> Guard {
    signals().get(kind).running += 1;
    Guard(kind)
}
pub fn input() -> Guard {
    enter(Activity::Input)
}
pub fn reading() -> Guard {
    enter(Activity::Reading)
}
pub fn current() -> Option<Activity> {
    signals().visible(Instant::now())
}
/// Returns `true` strictly while an `Activity::Input` guard is currently live
/// (excluding the 1350ms post-action visual fade tail).
pub fn input_active() -> bool {
    signals().input.running > 0
}
pub async fn during_input<F: std::future::Future>(job: F) -> F::Output {
    let _activity = input();
    job.await
}

// ---------------------------------------------------------------------------
// Decoupled Visual Agent Cursor Telemetry Bus (Phase 4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorMode {
    Uia,
    Physical,
    #[default]
    Target,
    Guide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorSpeed {
    Fast,
    #[default]
    Normal,
    Slow,
}

impl CursorSpeed {
    /// Returns the ease-out glide duration in milliseconds for `dist_px`:
    /// - `Fast`:   `45..=85` ms
    /// - `Normal`: `85..=155` ms
    /// - `Slow`:   `150..=280` ms
    pub fn glide_ms(self, dist_px: f32) -> u32 {
        let dist = if dist_px.is_finite() {
            dist_px.max(0.0)
        } else {
            0.0
        };
        match self {
            Self::Fast => (45.0 + dist / 15.0).round().clamp(45.0, 85.0) as u32,
            Self::Normal => (85.0 + dist / 10.0).round().clamp(85.0, 155.0) as u32,
            Self::Slow => (150.0 + dist / 6.0).round().clamp(150.0, 280.0) as u32,
        }
    }

    pub fn from_str_opt(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fast" => Some(Self::Fast),
            "normal" | "default" | "medium" => Some(Self::Normal),
            "slow" => Some(Self::Slow),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Normal => "normal",
            Self::Slow => "slow",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Fast => 0,
            Self::Normal => 1,
            Self::Slow => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Fast,
            2 => Self::Slow,
            _ => Self::Normal,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionHighlight {
    pub rect: [i32; 4],
    pub label: String,
    pub mark: Option<u32>,
    pub mode: CursorMode,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClickRipple {
    pub x: i32,
    pub y: i32,
    pub double: bool,
    pub right: bool,
    pub mode: CursorMode,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragTrail {
    pub from: [i32; 2],
    pub to: [i32; 2],
    pub active: bool,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CursorVisualSnapshot {
    pub target: Option<[i32; 2]>,
    pub from: Option<[i32; 2]>,
    pub label: String,
    pub mode: CursorMode,
    pub glide_ms: u32,
    pub updated_ms: u64,
    pub highlight: Option<SelectionHighlight>,
    pub ripple: Option<ClickRipple>,
    pub drag: Option<DragTrail>,
    pub control_active: bool,
    pub monitor_hint: Option<[i32; 4]>,
}

static VISUAL_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
static CURSOR_SPEED: AtomicU8 = AtomicU8::new(1); // CursorSpeed::Normal
static TAKEOVER_ENABLED: AtomicBool = AtomicBool::new(false);
static VISUAL: LazyLock<Mutex<CursorVisualSnapshot>> = LazyLock::new(Default::default);

fn visual() -> std::sync::MutexGuard<'static, CursorVisualSnapshot> {
    VISUAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Process-local monotonic clock in milliseconds (always >= 1 once emitted).
pub fn visual_now_ms() -> u64 {
    VISUAL_EPOCH.elapsed().as_millis() as u64 + 1
}

pub fn set_cursor_speed(speed: CursorSpeed) {
    CURSOR_SPEED.store(speed.to_u8(), Ordering::Release);
}

pub fn cursor_speed() -> CursorSpeed {
    CursorSpeed::from_u8(CURSOR_SPEED.load(Ordering::Acquire))
}

pub fn emit_cursor_move(x: i32, y: i32, label: impl Into<String>, mode: CursorMode) {
    let now = visual_now_ms();
    let speed = cursor_speed();
    let mut state = visual();
    let prev = state.target;
    let dist_px = prev
        .map(|[px, py]| ((x as f64 - px as f64).hypot(y as f64 - py as f64)) as f32)
        .unwrap_or(0.0);
    state.from = prev;
    state.target = Some([x, y]);
    state.label = label.into();
    state.mode = mode;
    state.glide_ms = speed.glide_ms(dist_px);
    state.updated_ms = now;
    state.monitor_hint = Some([x, y, 0, 0]);
}

pub fn emit_selection_box(
    rect: [i32; 4],
    label: impl Into<String>,
    mark: Option<u32>,
    mode: CursorMode,
) {
    let now = visual_now_ms();
    let mut state = visual();
    state.highlight = Some(SelectionHighlight {
        rect,
        label: label.into(),
        mark,
        mode,
        at_ms: now,
    });
    state.monitor_hint = Some(rect);
    state.updated_ms = now;
}

pub fn emit_click_ripple(x: i32, y: i32, double: bool, right: bool, mode: CursorMode) {
    let now = visual_now_ms();
    let mut state = visual();
    state.ripple = Some(ClickRipple {
        x,
        y,
        double,
        right,
        mode,
        at_ms: now,
    });
    state.monitor_hint = Some([x, y, 0, 0]);
    state.updated_ms = now;
}

pub fn emit_drag_trail(from: [i32; 2], to: [i32; 2], active: bool) {
    let now = visual_now_ms();
    let mut state = visual();
    state.drag = Some(DragTrail {
        from,
        to,
        active,
        at_ms: now,
    });
    state.monitor_hint = Some([to[0], to[1], 0, 0]);
    state.updated_ms = now;
}

pub fn set_control_active(active: bool) {
    TAKEOVER_ENABLED.store(active, Ordering::Release);
    visual().control_active = active;
}

/// Returns `true` when user takeover hooks should be armed (either an explicit
/// control lease is active via `set_control_active(true)` or an `activity::input()`
/// guard is currently running).
pub fn takeover_enabled() -> bool {
    TAKEOVER_ENABLED.load(Ordering::Acquire) || input_active()
}

pub fn set_monitor_hint(rect: Option<[i32; 4]>) {
    visual().monitor_hint = rect;
}

pub fn clear_visual_cues() {
    TAKEOVER_ENABLED.store(false, Ordering::Release);
    *visual() = CursorVisualSnapshot::default();
}

pub fn cursor_visual_snapshot() -> CursorVisualSnapshot {
    visual().clone()
}

/// Non-blocking bridge invoked from low-level `WH_MOUSE_LL` pointer hooks when genuine
/// non-injected physical user mouse click, wheel, or pointer movement occurs at `(x, y)`.
///
/// Delegates to [`crate::input_watch::notify_external_input_at_point`], which short-circuits
/// atomically when no windows are watched and uses `try_lock()` + an atomic fallback slot so
/// a low-level Windows hook never blocks or stalls system pointer input.
pub fn notify_physical_mouse_input(x: i32, y: i32) {
    crate::input_watch::notify_external_input_at_point(x, y);
}

#[cfg(test)]
mod tests {
    use super::*;

    static VISUAL_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Default::default);

    fn reset_visual_for_test() {
        clear_visual_cues();
        set_cursor_speed(CursorSpeed::Normal);
    }

    #[test]
    fn overlapping_read_does_not_flash_green_during_control() {
        let mut s = Signals::default();
        let now = Instant::now();
        s.reading.running = 1;
        assert_eq!(s.visible(now), Some(Activity::Reading));
        s.input.running = 1;
        assert_eq!(s.visible(now), Some(Activity::Input));
        s.input.running = 0;
        s.input.ended = Some(now);
        assert_eq!(
            s.visible(now + Duration::from_millis(950)),
            Some(Activity::Input)
        );
        assert_eq!(
            s.visible(now + Duration::from_secs(2)),
            Some(Activity::Reading)
        );
        s.reading.running = 0;
        assert_eq!(s.visible(now + Duration::from_secs(2)), None);
    }

    #[test]
    fn cursor_speed_glide_math_respects_bounds_and_ordering() {
        assert_eq!(CursorSpeed::default(), CursorSpeed::Normal);
        for d in [-10.0, 0.0, 50.0, 200.0, 500.0, 1200.0, 4000.0, f32::NAN] {
            let fast = CursorSpeed::Fast.glide_ms(d);
            let normal = CursorSpeed::Normal.glide_ms(d);
            let slow = CursorSpeed::Slow.glide_ms(d);
            assert!((45..=85).contains(&fast), "fast({d}) = {fast}");
            assert!((85..=155).contains(&normal), "normal({d}) = {normal}");
            assert!((150..=280).contains(&slow), "slow({d}) = {slow}");
            assert!(fast <= normal && normal <= slow);
        }
        // Monotonic with distance
        for speed in [CursorSpeed::Fast, CursorSpeed::Normal, CursorSpeed::Slow] {
            let near = speed.glide_ms(20.0);
            let mid = speed.glide_ms(300.0);
            let far = speed.glide_ms(2000.0);
            assert!(near <= mid && mid <= far);
            assert!(near < far);
        }
        assert_eq!(CursorSpeed::from_str_opt("fast"), Some(CursorSpeed::Fast));
        assert_eq!(
            CursorSpeed::from_str_opt("Normal"),
            Some(CursorSpeed::Normal)
        );
        assert_eq!(CursorSpeed::from_str_opt("SLOW"), Some(CursorSpeed::Slow));
        assert_eq!(CursorSpeed::from_str_opt("warp"), None);
    }

    #[test]
    fn visual_cues_update_snapshot_and_clear_cleanly() {
        let _guard = VISUAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_visual_for_test();

        set_cursor_speed(CursorSpeed::Fast);
        assert_eq!(cursor_speed(), CursorSpeed::Fast);

        emit_cursor_move(100, 200, "UIA · Performance", CursorMode::Uia);
        let snap1 = cursor_visual_snapshot();
        assert_eq!(snap1.from, None);
        assert_eq!(snap1.target, Some([100, 200]));
        assert_eq!(snap1.label, "UIA · Performance");
        assert_eq!(snap1.mode, CursorMode::Uia);
        assert_eq!(snap1.glide_ms, 45);
        assert!(snap1.updated_ms > 0);
        assert_eq!(snap1.monitor_hint, Some([100, 200, 0, 0]));

        // Second move tracks previous position in `from` and computes distance-scaled glide_ms.
        emit_cursor_move(700, 200, "Click [14]", CursorMode::Physical);
        let snap2 = cursor_visual_snapshot();
        assert_eq!(snap2.from, Some([100, 200]));
        assert_eq!(snap2.target, Some([700, 200]));
        assert_eq!(snap2.mode, CursorMode::Physical);
        assert_eq!(snap2.glide_ms, CursorSpeed::Fast.glide_ms(600.0));
        assert!(snap2.updated_ms >= snap1.updated_ms);

        emit_selection_box([50, 60, 120, 32], "Save", Some(14), CursorMode::Uia);
        emit_click_ripple(110, 76, true, false, CursorMode::Uia);
        emit_drag_trail([10, 20], [300, 400], true);
        set_control_active(true);

        let snap3 = cursor_visual_snapshot();
        assert!(snap3.control_active);
        assert!(takeover_enabled());
        let hl = snap3.highlight.as_ref().expect("highlight present");
        assert_eq!(hl.rect, [50, 60, 120, 32]);
        assert_eq!(hl.label, "Save");
        assert_eq!(hl.mark, Some(14));
        assert_eq!(hl.mode, CursorMode::Uia);
        let rip = snap3.ripple.as_ref().expect("ripple present");
        assert_eq!((rip.x, rip.y, rip.double, rip.right), (110, 76, true, false));
        let drag = snap3.drag.as_ref().expect("drag present");
        assert_eq!((drag.from, drag.to, drag.active), ([10, 20], [300, 400], true));

        clear_visual_cues();
        let cleared = cursor_visual_snapshot();
        assert_eq!(cleared, CursorVisualSnapshot::default());
        assert!(!takeover_enabled());
        // Speed preference persists across cue clears.
        assert_eq!(cursor_speed(), CursorSpeed::Fast);

        reset_visual_for_test();
    }

    #[test]
    fn takeover_enabled_tracks_both_control_active_and_input_guard() {
        let _guard = VISUAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_visual_for_test();

        assert!(!takeover_enabled());
        {
            let _in = input();
            assert!(input_active());
            assert!(takeover_enabled());
        }
        assert!(!input_active());
        assert!(!takeover_enabled());

        set_control_active(true);
        assert!(takeover_enabled());
        set_control_active(false);
        assert!(!takeover_enabled());

        reset_visual_for_test();
    }

    #[test]
    fn notify_physical_mouse_input_returns_immediately() {
        let started = Instant::now();
        notify_physical_mouse_input(100, 100);
        assert!(started.elapsed() < Duration::from_millis(250));
    }
}
